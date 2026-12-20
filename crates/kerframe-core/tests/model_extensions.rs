//! Regression coverage for the updated core schema: clip content variants, time remapping,
//! compounds, transitions, masks, color-grade triples and shared export DTO extensions.

use std::sync::Arc;

use kerframe_core::{
    Animated, AnimatedProperty, AnimatedValue, Asset, AssetId, AssetKind, AssetMetadata,
    AudioCrossfade, AudioStreamInfo, AudioTimeStretch, CanvasSettings, Clip, ClipId, CompoundId,
    CoreError, EditCommand, EditSource, Effect, EffectId, EffectKind, EffectParam, ExportConfig,
    ExportStatus, Interpolation, Keyframe, LinkGroupId, Mask, MaskKind, Project, ProjectEngine,
    PropertyChange, RippleScope, SlideDirection, SmartCutStats, SpeedCurve, SpeedPoint,
    TextClipData, TimeRemap, Timeline, Track, TrackColor, TrackId, TrackKind, Transaction,
    Transition, TransitionAlignment, TransitionKind, TransitionParams, TrimEdge, Vec2,
    from_json_str, online_asset, to_json_string,
};

fn video_asset(id: &str, duration_us: i64) -> Asset {
    online_asset(Asset::new(
        AssetId::from(id),
        AssetKind::Video,
        format!("{id}.mp4"),
        format!("/media/{id}.mp4"),
        AssetMetadata {
            duration_us,
            width: 640,
            height: 360,
            ..AssetMetadata::default()
        },
    ))
}

fn audio_asset(id: &str, duration_us: i64) -> Asset {
    online_asset(Asset::new(
        AssetId::from(id),
        AssetKind::Audio,
        format!("{id}.wav"),
        format!("/media/{id}.wav"),
        AssetMetadata {
            duration_us,
            audio_streams: vec![AudioStreamInfo {
                stream_index: 0,
                codec: "pcm_s16le".to_owned(),
                sample_rate: 48_000,
                channels: 2,
                language: None,
            }],
            ..AssetMetadata::default()
        },
    ))
}

fn image_asset(id: &str) -> Asset {
    online_asset(Asset::new(
        AssetId::from(id),
        AssetKind::Image,
        format!("{id}.png"),
        format!("/media/{id}.png"),
        AssetMetadata {
            width: 640,
            height: 360,
            ..AssetMetadata::default()
        },
    ))
}

fn track_with(id: &str, kind: TrackKind, clips: Vec<Clip>) -> Track {
    let mut track = Track::new(TrackId::from(id), kind, id);
    track.clips = clips.into_iter().map(Arc::new).collect();
    track
}

fn timeline_with(track_id: &str, clips: Vec<Clip>) -> Timeline {
    Timeline {
        work_area: None,
        tracks: vec![Arc::new(track_with(track_id, TrackKind::Video, clips))],
    }
}

fn project_with_tracks(
    assets: Vec<Asset>,
    tracks: Vec<Track>,
    compounds: impl IntoIterator<Item = (CompoundId, Timeline)>,
) -> Project {
    let mut project = Project::new(CanvasSettings::default());
    for asset in assets {
        project.insert_asset(asset);
    }
    project.timeline.tracks = tracks.into_iter().map(Arc::new).collect();
    project.compounds = compounds.into_iter().collect();
    project
}

fn text_clip(id: &str, timeline_start: i64, duration: i64) -> Clip {
    Clip::new_text(
        ClipId::from(id),
        TextClipData::plain("hello"),
        timeline_start,
        duration,
    )
}

fn media_clip(
    id: &str,
    asset_id: &str,
    timeline_start: i64,
    source_in: i64,
    duration: i64,
) -> Clip {
    Clip::new_media(
        ClipId::from(id),
        AssetId::from(asset_id),
        timeline_start,
        source_in,
        duration,
    )
}

fn simple_project(clip: Clip, track_kind: TrackKind, assets: Vec<Asset>) -> Project {
    project_with_tracks(assets, vec![track_with("t1", track_kind, vec![clip])], [])
}

#[test]
fn clip_content_serde_and_track_compatibility() {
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

    // Media compatibility.
    let assets = || vec![video_asset("v1", 10_000_000), audio_asset("a1", 10_000_000)];
    assert!(
        simple_project(
            media_clip("m", "v1", 0, 0, 1_000_000),
            TrackKind::Video,
            assets()
        )
        .validate()
        .is_ok()
    );
    assert!(
        simple_project(
            media_clip("m", "v1", 0, 0, 1_000_000),
            TrackKind::Audio,
            assets()
        )
        .validate()
        .is_err()
    );
    assert!(
        simple_project(
            media_clip("m", "a1", 0, 0, 1_000_000),
            TrackKind::Audio,
            assets()
        )
        .validate()
        .is_ok()
    );
    assert!(
        simple_project(
            media_clip("m", "a1", 0, 0, 1_000_000),
            TrackKind::Video,
            assets()
        )
        .validate()
        .is_err()
    );

    // Text and adjustment compatibility.
    assert!(
        simple_project(
            text_clip("txt", 0, 1_000_000),
            TrackKind::OverlayText,
            assets()
        )
        .validate()
        .is_ok()
    );
    assert!(
        simple_project(text_clip("txt", 0, 1_000_000), TrackKind::Video, assets())
            .validate()
            .is_err()
    );
    assert!(
        simple_project(text_clip("txt", 0, 1_000_000), TrackKind::Audio, assets())
            .validate()
            .is_err()
    );
    assert!(
        simple_project(adjustment.clone(), TrackKind::Video, assets())
            .validate()
            .is_ok()
    );
    assert!(
        simple_project(adjustment.clone(), TrackKind::OverlayText, assets())
            .validate()
            .is_ok()
    );
    assert!(
        simple_project(adjustment.clone(), TrackKind::Audio, assets())
            .validate()
            .is_err()
    );
    let mut nonzero_adjustment = adjustment;
    nonzero_adjustment.source_in = 1;
    assert!(
        simple_project(nonzero_adjustment, TrackKind::Video, assets())
            .validate()
            .is_err()
    );

    // Compound compatibility and reference checks.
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
            assets(),
            vec![track_with("v", TrackKind::Video, vec![cmp.clone()])],
            [compound_timeline()]
        )
        .validate()
        .is_ok()
    );
    assert!(
        project_with_tracks(
            assets(),
            vec![track_with("a", TrackKind::Audio, vec![cmp.clone()])],
            [compound_timeline()]
        )
        .validate()
        .is_ok()
    );
    assert!(
        project_with_tracks(
            assets(),
            vec![track_with("txt", TrackKind::OverlayText, vec![cmp.clone()])],
            [compound_timeline()]
        )
        .validate()
        .is_err()
    );
    assert!(
        project_with_tracks(
            assets(),
            vec![track_with("v", TrackKind::Video, vec![cmp])],
            []
        )
        .validate()
        .is_err()
    );

    // Link groups reject empty identifiers.
    let group = LinkGroupId::from("");
    let mut linked = media_clip("m", "v1", 0, 0, 1_000_000);
    linked.link_group = Some(group);
    assert!(
        simple_project(linked, TrackKind::Video, assets())
            .validate()
            .is_err()
    );
    let mut linked = media_clip("m", "v1", 0, 0, 1_000_000);
    linked.link_group = Some(LinkGroupId::from("g1"));
    let project = simple_project(linked, TrackKind::Video, assets());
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
        simple_project(frozen_text, TrackKind::OverlayText, assets())
            .validate()
            .is_err()
    );
}

#[test]
fn time_remap_validation_math_and_pitch_preservation() {
    for speed in [1.0, 0.5, 8.0, 1000.0] {
        let remap = TimeRemap::Constant {
            speed,
            reverse: false,
        };
        assert!(remap.validate().is_ok());
    }
    for speed in [0.0, -1.0, f64::NAN, f64::INFINITY, 1000.001] {
        let remap = TimeRemap::Constant {
            speed,
            reverse: false,
        };
        assert!(remap.validate().is_err());
    }
    assert!(
        TimeRemap::Constant {
            speed: 2.0,
            reverse: true,
        }
        .validate()
        .is_ok()
    );

    assert!(SpeedCurve::default().validate().is_ok());
    let empty = SpeedCurve { points: vec![] };
    assert_curve_invalid(&empty);
    let negative_time = SpeedCurve {
        points: vec![SpeedPoint {
            time_us: -1,
            speed: 1.0,
        }],
    };
    assert_curve_invalid(&negative_time);
    let unordered = SpeedCurve {
        points: vec![
            SpeedPoint {
                time_us: 1_000,
                speed: 1.0,
            },
            SpeedPoint {
                time_us: 1_000,
                speed: 2.0,
            },
        ],
    };
    assert_curve_invalid(&unordered);
    let decreasing = SpeedCurve {
        points: vec![
            SpeedPoint {
                time_us: 2_000,
                speed: 1.0,
            },
            SpeedPoint {
                time_us: 1_000,
                speed: 2.0,
            },
        ],
    };
    assert_curve_invalid(&decreasing);
    for speed in [0.0, -1.0, f64::NAN, 1000.1] {
        let invalid_speed = SpeedCurve {
            points: vec![SpeedPoint { time_us: 0, speed }],
        };
        assert_curve_invalid(&invalid_speed);
    }

    let curve = SpeedCurve {
        points: vec![
            SpeedPoint {
                time_us: 0,
                speed: 1.0,
            },
            SpeedPoint {
                time_us: 1_000_000,
                speed: 3.0,
            },
        ],
    };
    assert!(curve.validate().is_ok());
    assert!((curve.speed_at(0) - 1.0).abs() < 1e-12);
    assert!((curve.speed_at(500_000) - 2.0).abs() < 1e-12);
    assert!((curve.speed_at(1_000_000) - 3.0).abs() < 1e-12);
    assert!((curve.speed_at(2_000_000) - 3.0).abs() < 1e-12);
    assert_eq!(curve.integral_us(0), Some(0));
    assert_eq!(curve.integral_us(500_000), Some(750_000));
    assert_eq!(curve.integral_us(1_000_000), Some(2_000_000));
    assert_eq!(curve.integral_us(2_000_000), Some(5_000_000));
    assert_eq!(curve.inverse_integral_us(750_000), Some(500_000));
    assert_eq!(curve.inverse_integral_us(2_000_000), Some(1_000_000));
    assert_eq!(curve.inverse_integral_us(5_000_000), Some(2_000_000));

    let mut clip = media_clip("c", "v1", 0, 100_000, 1_000_000);
    clip.time_remap = TimeRemap::Constant {
        speed: 2.0,
        reverse: false,
    };
    assert_eq!(clip.source_time_at(0), Some(100_000));
    assert_eq!(clip.source_time_at(500_000), Some(1_100_000));
    assert_eq!(clip.source_end(), Some(2_100_000));
    clip.time_remap = TimeRemap::Constant {
        speed: 2.0,
        reverse: true,
    };
    assert_eq!(clip.source_time_at(0), Some(2_100_000));
    assert_eq!(clip.source_time_at(500_000), Some(1_100_000));
    assert_eq!(clip.source_time_at(1_000_000), Some(100_000));
    clip.time_remap = TimeRemap::SpeedCurve {
        curve,
        reverse: false,
    };
    assert_eq!(clip.source_time_at(0), Some(100_000));
    assert_eq!(clip.source_time_at(500_000), Some(850_000));
    assert_eq!(clip.source_end(), Some(2_100_000));
    clip.time_remap = TimeRemap::FreezeFrame {
        source_time_us: 700_000,
    };
    assert_eq!(clip.source_time_at(0), Some(700_000));
    assert_eq!(clip.source_time_at(999_999), Some(700_000));
    assert_eq!(clip.source_end(), Some(100_000));

    // Freeze-frame bounds follow the referenced asset.
    let freeze = |source_time_us| {
        let mut frozen = media_clip("f", "v1", 0, 0, 1_000_000);
        frozen.time_remap = TimeRemap::FreezeFrame { source_time_us };
        simple_project(
            frozen,
            TrackKind::Video,
            vec![video_asset("v1", 10_000_000)],
        )
        .validate()
    };
    assert!(freeze(0).is_ok());
    assert!(freeze(10_000_000).is_ok());
    assert!(freeze(10_000_001).is_err());
    assert!(freeze(-1).is_err());

    // Source bounds account for remapping.
    let mut too_long = media_clip("long", "v1", 0, 4_000_000, 2_000_000);
    too_long.time_remap = TimeRemap::Constant {
        speed: 1.0,
        reverse: false,
    };
    assert!(
        simple_project(
            too_long,
            TrackKind::Video,
            vec![video_asset("v1", 5_000_000)]
        )
        .validate()
        .is_err()
    );

    // Pitch-preserving stretch is limited to 0.125x..=8x constant forward playback.
    let pitch_project = |remap: TimeRemap| {
        let mut audio = media_clip("a", "a1", 0, 0, 1_000_000);
        audio.time_remap = remap;
        audio.audio.time_stretch = AudioTimeStretch::PitchPreserved;
        simple_project(audio, TrackKind::Audio, vec![audio_asset("a1", 10_000_000)]).validate()
    };
    assert!(
        pitch_project(TimeRemap::Constant {
            speed: 0.125,
            reverse: false,
        })
        .is_ok()
    );
    assert!(
        pitch_project(TimeRemap::Constant {
            speed: 8.0,
            reverse: false,
        })
        .is_ok()
    );
    for remap in [
        TimeRemap::Constant {
            speed: 0.124,
            reverse: false,
        },
        TimeRemap::Constant {
            speed: 8.001,
            reverse: false,
        },
        TimeRemap::Constant {
            speed: 2.0,
            reverse: true,
        },
        TimeRemap::SpeedCurve {
            curve: SpeedCurve::default(),
            reverse: false,
        },
        TimeRemap::FreezeFrame { source_time_us: 0 },
    ] {
        assert!(pitch_project(remap).is_err());
    }
}

fn assert_curve_invalid(curve: &SpeedCurve) {
    assert!(curve.validate().is_err());
    let mut clip = media_clip("c", "v1", 0, 0, 1_000_000);
    clip.time_remap = TimeRemap::SpeedCurve {
        curve: curve.clone(),
        reverse: false,
    };
    assert!(
        simple_project(clip, TrackKind::Video, vec![video_asset("v1", 10_000_000)])
            .validate()
            .is_err()
    );
}

#[test]
fn compounds_dag_depth_bounds_and_references() {
    let assets = || vec![video_asset("v1", 10_000_000)];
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
            assets(),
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
            assets(),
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
        assets(),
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
        assets(),
        vec![],
        [
            (CompoundId::from("c1"), timeline_with("t-c1", vec![a_to_b])),
            (CompoundId::from("c2"), timeline_with("t-c2", vec![b_to_a])),
        ],
    );
    assert!(project.validate().is_err());

    // Depth 8 is allowed, depth 9 is rejected.
    assert!(chain_project(assets(), 8).validate().is_ok());
    assert!(chain_project(assets(), 9).validate().is_err());

    // Duplicate track/clip/effect IDs across nested timelines are rejected.
    let duplicate_clip = media_clip("dup", "v1", 0, 0, 1_000_000);
    let project = project_with_tracks(
        assets(),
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
        assets(),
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

    // RemoveAsset sees references inside compounds.
    let compound_clip =
        Clip::new_compound(ClipId::from("cmp"), CompoundId::from("c1"), 0, 0, 2_000_000);
    let project = project_with_tracks(
        assets(),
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
        assets(),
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

fn chain_project(assets: Vec<Asset>, depth: usize) -> Project {
    let mut compounds = Vec::new();
    for index in 1..=depth {
        let clip = if index == depth {
            media_clip("leaf", "v1", 0, 0, 1_000_000)
        } else {
            Clip::new_compound(
                ClipId::from(format!("clip-{index}")),
                CompoundId::from(format!("c{}", index + 1)),
                0,
                0,
                1_000_000,
            )
        };
        compounds.push((
            CompoundId::from(format!("c{index}")),
            timeline_with(&format!("track-{index}"), vec![clip]),
        ));
    }
    let top = Clip::new_compound(ClipId::from("top"), CompoundId::from("c1"), 0, 0, 1_000_000);
    project_with_tracks(
        assets,
        vec![track_with("v", TrackKind::Video, vec![top])],
        compounds,
    )
}

fn transition(
    id: &str,
    left: &str,
    right: &str,
    kind: TransitionKind,
    params: TransitionParams,
    duration_us: i64,
    alignment: TransitionAlignment,
) -> Transition {
    Transition {
        id: kerframe_core::TransitionId::from(id),
        left_clip_id: ClipId::from(left),
        right_clip_id: ClipId::from(right),
        kind,
        duration_us,
        alignment,
        params,
    }
}

fn transition_project(
    clips: Vec<Clip>,
    transitions: Vec<Transition>,
    assets: Vec<Asset>,
) -> Project {
    let mut track = track_with("v", TrackKind::Video, clips);
    track.transitions = transitions;
    project_with_tracks(assets, vec![track], [])
}

#[test]
fn transitions_validate_params_handles_order_and_overlap() {
    let assets = || vec![video_asset("v1", 10_000_000)];
    let clips = || {
        vec![
            media_clip("a", "v1", 0, 0, 2_000_000),
            media_clip("b", "v1", 2_000_000, 5_000_000, 2_000_000),
        ]
    };
    let dissolve = |duration_us| {
        transition(
            "t1",
            "a",
            "b",
            TransitionKind::CrossDissolve,
            TransitionParams::CrossDissolve,
            duration_us,
            TransitionAlignment::Center,
        )
    };
    assert!(
        transition_project(clips(), vec![dissolve(1_000_000)], assets())
            .validate()
            .is_ok()
    );

    let center = transition(
        "odd",
        "a",
        "b",
        TransitionKind::CrossDissolve,
        TransitionParams::CrossDissolve,
        1_000_001,
        TransitionAlignment::Center,
    );
    assert_eq!(center.overlap_after_end(), 500_000);
    assert_eq!(center.overlap_before_start(), 500_001);
    let start = transition(
        "start",
        "a",
        "b",
        TransitionKind::CrossDissolve,
        TransitionParams::CrossDissolve,
        1_000_001,
        TransitionAlignment::StartAtCut,
    );
    assert_eq!(start.overlap_after_end(), 1_000_001);
    assert_eq!(start.overlap_before_start(), 0);
    let end = transition(
        "end",
        "a",
        "b",
        TransitionKind::CrossDissolve,
        TransitionParams::CrossDissolve,
        1_000_001,
        TransitionAlignment::EndAtCut,
    );
    assert_eq!(end.overlap_after_end(), 0);
    assert_eq!(end.overlap_before_start(), 1_000_001);

    // Kind/params matching and ranges.
    let mismatched = transition(
        "bad",
        "a",
        "b",
        TransitionKind::DipToBlack,
        TransitionParams::CrossDissolve,
        500_000,
        TransitionAlignment::Center,
    );
    assert!(
        transition_project(clips(), vec![mismatched], assets())
            .validate()
            .is_err()
    );
    let wipe_angle = transition(
        "wipe",
        "a",
        "b",
        TransitionKind::Wipe,
        TransitionParams::Wipe {
            angle_deg: 360.0,
            feather: 0.0,
        },
        500_000,
        TransitionAlignment::Center,
    );
    assert!(
        transition_project(clips(), vec![wipe_angle], assets())
            .validate()
            .is_err()
    );
    let wipe_feather = transition(
        "wipe",
        "a",
        "b",
        TransitionKind::Wipe,
        TransitionParams::Wipe {
            angle_deg: 90.0,
            feather: 1.1,
        },
        500_000,
        TransitionAlignment::Center,
    );
    assert!(
        transition_project(clips(), vec![wipe_feather], assets())
            .validate()
            .is_err()
    );
    let bad_dip = transition(
        "dip",
        "a",
        "b",
        TransitionKind::DipToBlack,
        TransitionParams::DipToBlack {
            dip_color: [0.0, f32::NAN, 0.0],
        },
        500_000,
        TransitionAlignment::Center,
    );
    assert!(
        transition_project(clips(), vec![bad_dip], assets())
            .validate()
            .is_err()
    );
    let slide = transition(
        "slide",
        "a",
        "b",
        TransitionKind::Slide,
        TransitionParams::Slide {
            direction: SlideDirection::Up,
        },
        500_000,
        TransitionAlignment::Center,
    );
    assert!(
        transition_project(clips(), vec![slide], assets())
            .validate()
            .is_ok()
    );

    // Unknown clips, non-adjacent clips, gaps, duplicate IDs/pairs and ordering.
    let mut unknown = dissolve(500_000);
    unknown.right_clip_id = ClipId::from("missing");
    assert!(
        transition_project(clips(), vec![unknown], assets())
            .validate()
            .is_err()
    );
    let not_touching = vec![
        media_clip("a", "v1", 0, 0, 2_000_000),
        media_clip("b", "v1", 2_100_000, 5_000_000, 1_900_000),
    ];
    assert!(
        transition_project(not_touching, vec![dissolve(500_000)], assets())
            .validate()
            .is_err()
    );
    let duplicate_pair = vec![dissolve(500_000), {
        let mut second = dissolve(400_000);
        second.id = kerframe_core::TransitionId::from("t2");
        second
    }];
    assert!(
        transition_project(clips(), duplicate_pair, assets())
            .validate()
            .is_err()
    );
    let duplicate_id = vec![dissolve(500_000), {
        let mut second = dissolve(400_000);
        second.left_clip_id = ClipId::from("b");
        second.right_clip_id = ClipId::from("c");
        second
    }];
    let three = vec![
        media_clip("a", "v1", 0, 0, 2_000_000),
        media_clip("b", "v1", 2_000_000, 5_000_000, 2_000_000),
        media_clip("c", "v1", 4_000_000, 5_000_000, 2_000_000),
    ];
    assert!(
        transition_project(three, duplicate_id, assets())
            .validate()
            .is_err()
    );
    let reversed_order = vec![
        transition(
            "t2",
            "b",
            "c",
            TransitionKind::CrossDissolve,
            TransitionParams::CrossDissolve,
            500_000,
            TransitionAlignment::Center,
        ),
        dissolve(500_000),
    ];
    let three = vec![
        media_clip("a", "v1", 0, 0, 2_000_000),
        media_clip("b", "v1", 2_000_000, 5_000_000, 2_000_000),
        media_clip("c", "v1", 4_000_000, 5_000_000, 2_000_000),
    ];
    assert!(
        transition_project(three, reversed_order, assets())
            .validate()
            .is_err()
    );

    // Handle checks: right head handle, left tail handle and reverse clip handle swaps.
    let short_head = vec![
        media_clip("a", "v1", 0, 0, 2_000_000),
        media_clip("b", "v1", 2_000_000, 400_000, 2_000_000),
    ];
    assert!(
        transition_project(short_head, vec![dissolve(1_000_000)], assets())
            .validate()
            .is_err()
    );
    let no_tail = vec![
        media_clip("a", "v1", 0, 8_000_000, 2_000_000),
        media_clip("b", "v1", 2_000_000, 5_000_000, 2_000_000),
    ];
    assert!(
        transition_project(no_tail.clone(), vec![dissolve(1_000_000)], assets())
            .validate()
            .is_err()
    );
    let end_at_cut = transition(
        "end",
        "a",
        "b",
        TransitionKind::CrossDissolve,
        TransitionParams::CrossDissolve,
        1_000_000,
        TransitionAlignment::EndAtCut,
    );
    assert!(
        transition_project(no_tail, vec![end_at_cut], assets())
            .validate()
            .is_ok()
    );

    let mut reversed = media_clip("a", "v1", 0, 0, 2_000_000);
    reversed.time_remap = TimeRemap::Constant {
        speed: 1.0,
        reverse: true,
    };
    let reversed_clips = vec![
        reversed,
        media_clip("b", "v1", 2_000_000, 5_000_000, 2_000_000),
    ];
    assert!(
        transition_project(reversed_clips, vec![dissolve(1_000_000)], assets())
            .validate()
            .is_err()
    );
    let mut reversed_with_head = media_clip("a", "v1", 0, 1_000_000, 2_000_000);
    reversed_with_head.time_remap = TimeRemap::Constant {
        speed: 1.0,
        reverse: true,
    };
    let reversed_clips = vec![
        reversed_with_head,
        media_clip("b", "v1", 2_000_000, 5_000_000, 2_000_000),
    ];
    assert!(
        transition_project(reversed_clips, vec![dissolve(1_000_000)], assets())
            .validate()
            .is_ok()
    );

    // Static clips hold their frame without source handles, but overlap still cannot exceed duration.
    let stills = vec![
        media_clip("a", "img", 0, 0, 500_000),
        media_clip("b", "img", 500_000, 0, 500_000),
    ];
    assert!(
        transition_project(
            stills.clone(),
            vec![dissolve(1_000_000)],
            vec![image_asset("img")]
        )
        .validate()
        .is_ok()
    );
    assert!(
        transition_project(stills, vec![dissolve(1_000_001)], vec![image_asset("img")])
            .validate()
            .is_err()
    );

    // Two transitions on one clip must not overlap beyond its duration.
    let make_middle = |duration_us| {
        vec![
            media_clip("a", "v1", 0, 0, 1_000_000),
            media_clip("b", "v1", 1_000_000, 5_000_000, duration_us),
            media_clip("c", "v1", 1_000_000 + duration_us, 5_000_000, 1_000_000),
        ]
    };
    let transitions = |duration_us| {
        vec![
            transition(
                "t1",
                "a",
                "b",
                TransitionKind::CrossDissolve,
                TransitionParams::CrossDissolve,
                duration_us,
                TransitionAlignment::Center,
            ),
            transition(
                "t2",
                "b",
                "c",
                TransitionKind::CrossDissolve,
                TransitionParams::CrossDissolve,
                duration_us,
                TransitionAlignment::Center,
            ),
        ]
    };
    assert!(
        transition_project(make_middle(800_000), transitions(700_000), assets())
            .validate()
            .is_ok()
    );
    assert!(
        transition_project(make_middle(800_000), transitions(900_000), assets())
            .validate()
            .is_err()
    );

    // Non-positive duration and empty IDs are rejected.
    assert!(
        transition_project(clips(), vec![dissolve(0)], assets())
            .validate()
            .is_err()
    );
    let mut empty_id = dissolve(500_000);
    empty_id.id = kerframe_core::TransitionId::from("");
    assert!(
        transition_project(clips(), vec![empty_id], assets())
            .validate()
            .is_err()
    );

    // Audio tracks use AudioParams.crossfade_out instead of visual transitions.
    let audio_clips = vec![
        media_clip("aa", "a1", 0, 0, 1_000_000),
        media_clip("ab", "a1", 1_000_000, 5_000_000, 1_000_000),
    ];
    let audio_transition = vec![transition(
        "audio-t",
        "aa",
        "ab",
        TransitionKind::CrossDissolve,
        TransitionParams::CrossDissolve,
        500_000,
        TransitionAlignment::Center,
    )];
    let audio_project = project_with_tracks(
        vec![audio_asset("a1", 10_000_000)],
        vec![{
            let mut track = track_with("audio", TrackKind::Audio, audio_clips);
            track.transitions = audio_transition;
            track
        }],
        [],
    );
    assert!(audio_project.validate().is_err());

    // Transition IDs are globally unique across all tracks and compounds.
    let mut first_track = track_with(
        "v1",
        TrackKind::Video,
        vec![
            media_clip("a1", "v1", 0, 0, 2_000_000),
            media_clip("b1", "v1", 2_000_000, 5_000_000, 2_000_000),
        ],
    );
    first_track.transitions = vec![transition(
        "dup-transition",
        "a1",
        "b1",
        TransitionKind::CrossDissolve,
        TransitionParams::CrossDissolve,
        500_000,
        TransitionAlignment::Center,
    )];
    let mut second_track = track_with(
        "v2",
        TrackKind::Video,
        vec![
            media_clip("a2", "v1", 0, 0, 2_000_000),
            media_clip("b2", "v1", 2_000_000, 5_000_000, 2_000_000),
        ],
    );
    second_track.transitions = vec![transition(
        "dup-transition",
        "a2",
        "b2",
        TransitionKind::CrossDissolve,
        TransitionParams::CrossDissolve,
        500_000,
        TransitionAlignment::Center,
    )];
    let duplicate_transition_project = project_with_tracks(
        vec![video_asset("v1", 10_000_000)],
        vec![first_track, second_track],
        [],
    );
    assert!(matches!(
        duplicate_transition_project.validate().unwrap_err(),
        CoreError::DuplicateId {
            kind: "transition",
            ..
        }
    ));
}

#[test]
fn masks_validate_serde_and_attach_to_clips_and_effects() {
    let default_mask: Mask = serde_json::from_str("{}").unwrap();
    assert_eq!(default_mask, Mask::default());
    assert_eq!(default_mask.kind, MaskKind::Rect);
    assert_eq!(default_mask.center, Animated::Static(Vec2::ZERO));
    assert_eq!(default_mask.size, Animated::Static(Vec2::new(1.0, 1.0)));
    assert_eq!(default_mask.rotation_deg, Animated::Static(0.0));
    assert_eq!(default_mask.feather, Animated::Static(0.0));
    assert!(!default_mask.invert);

    let assets = || vec![video_asset("v1", 10_000_000)];
    let mask_project = |mask: Mask| {
        let mut clip = media_clip("m", "v1", 0, 0, 1_000_000);
        clip.mask = Some(mask);
        simple_project(clip, TrackKind::Video, assets())
    };
    let mut valid = Mask {
        kind: MaskKind::Ellipse,
        invert: true,
        ..Mask::default()
    };
    assert!(mask_project(valid.clone()).validate().is_ok());
    let json = serde_json::to_string(&valid).unwrap();
    assert_eq!(serde_json::from_str::<Mask>(&json).unwrap(), valid);

    valid.size = Animated::Static(Vec2::new(0.0, 0.5));
    assert!(mask_project(valid.clone()).validate().is_err());
    valid.size = Animated::Static(Vec2::new(0.5, 1.001));
    assert!(mask_project(valid.clone()).validate().is_err());
    valid.size = Animated::Static(Vec2::new(f32::NAN, 0.5));
    assert!(mask_project(valid.clone()).validate().is_err());
    valid.size = Animated::Static(Vec2::new(0.5, 0.5));
    valid.feather = Animated::Static(-0.1);
    assert!(mask_project(valid.clone()).validate().is_err());
    valid.feather = Animated::Static(1.1);
    assert!(mask_project(valid.clone()).validate().is_err());
    valid.feather = Animated::Static(0.5);
    valid.rotation_deg = Animated::Static(f32::INFINITY);
    assert!(mask_project(valid.clone()).validate().is_err());
    valid.rotation_deg = Animated::Static(0.0);
    valid.center = Animated::Static(Vec2::new(f32::NAN, 0.0));
    assert!(mask_project(valid).validate().is_err());

    let keyframed_mask = Mask {
        center: Animated::Keyframed(vec![
            Keyframe::new(0, Vec2::new(0.0, 0.0), Interpolation::Linear),
            Keyframe::new(1_000_000, Vec2::new(0.2, 0.1), Interpolation::Linear),
        ]),
        size: Animated::Keyframed(vec![
            Keyframe::new(0, Vec2::new(0.5, 0.5), Interpolation::Linear),
            Keyframe::new(1_000_000, Vec2::new(1.0, 1.0), Interpolation::Linear),
        ]),
        feather: Animated::Keyframed(vec![
            Keyframe::new(0, 0.0, Interpolation::Linear),
            Keyframe::new(1_000_000, 0.25, Interpolation::Linear),
        ]),
        ..Mask::default()
    };
    assert!(mask_project(keyframed_mask.clone()).validate().is_ok());
    let mut late_key = keyframed_mask;
    late_key.rotation_deg =
        Animated::Keyframed(vec![Keyframe::new(1_000_001, 45.0, Interpolation::Linear)]);
    assert!(mask_project(late_key).validate().is_err());

    // Effect masks share the same contract.
    let mut effect = Effect::new(EffectId::from("fx"), EffectKind::color_grade());
    assert!(effect.mask.is_none());
    effect.mask = Some(Mask::default());
    let mut clip = media_clip("m", "v1", 0, 0, 1_000_000);
    clip.effects.push(effect.clone());
    assert!(
        simple_project(clip, TrackKind::Video, assets())
            .validate()
            .is_ok()
    );
    let json = serde_json::to_value(&effect).unwrap();
    assert_eq!(json["mask"]["kind"], "rect");
    let bad_mask = Mask {
        size: Animated::Static(Vec2::new(0.0, 1.0)),
        ..Mask::default()
    };
    effect.mask = Some(bad_mask);
    let mut clip = media_clip("m", "v1", 0, 0, 1_000_000);
    clip.effects.push(effect);
    assert!(
        simple_project(clip, TrackKind::Video, assets())
            .validate()
            .is_err()
    );

    // Trimming preserves valid sub-epsilon mask values and only clamps synthesized boundary keys.
    let mut tiny_clip = media_clip("tiny", "v1", 0, 0, 2_000_000);
    tiny_clip.mask = Some(Mask {
        size: Animated::Static(Vec2::new(1.0e-8, 5.0e-8)),
        ..Mask::default()
    });
    let mut tiny_project = Project::new(CanvasSettings::default());
    tiny_project.insert_asset(video_asset("v1", 10_000_000));
    tiny_project.push_track(track_with("v", TrackKind::Video, vec![tiny_clip]));
    let mut tiny_engine = ProjectEngine::new(tiny_project).unwrap();
    tiny_engine
        .apply(Transaction::new(
            "trim mask clip",
            EditSource::Human,
            vec![EditCommand::TrimClip {
                clip_id: ClipId::from("tiny"),
                edge: TrimEdge::End,
                new_boundary: 1_000_000,
            }],
        ))
        .unwrap();
    let tiny_mask = tiny_engine
        .project()
        .find_clip(&ClipId::from("tiny"))
        .unwrap()
        .2
        .mask
        .clone()
        .unwrap();
    assert_eq!(tiny_mask.size, Animated::Static(Vec2::new(1.0e-8, 5.0e-8)));
}

#[test]
fn color_grade_triples_legacy_scalars_and_keyframes() {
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

    let assets = || vec![video_asset("v1", 10_000_000)];
    let grade = |kind: EffectKind| {
        let mut clip = media_clip("m", "v1", 0, 0, 1_000_000);
        clip.effects.push(Effect::new(EffectId::from("fx"), kind));
        simple_project(clip, TrackKind::Video, assets()).validate()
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

    // Color keyframes via the generic command and animated color value.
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
fn split_and_trim_time_remap_edge_cases() {
    let mut project = Project::new(CanvasSettings::default());
    project.insert_asset(video_asset("v1", 20_000_000));
    let mut curve_clip = media_clip("curve", "v1", 0, 0, 4_000_000);
    curve_clip.time_remap = TimeRemap::SpeedCurve {
        curve: SpeedCurve {
            points: vec![
                SpeedPoint {
                    time_us: 0,
                    speed: 1.0,
                },
                SpeedPoint {
                    time_us: 2_000_000,
                    speed: 3.0,
                },
            ],
        },
        reverse: false,
    };
    let mut reverse_clip = media_clip("rev", "v1", 5_000_000, 0, 4_000_000);
    reverse_clip.time_remap = TimeRemap::Constant {
        speed: 2.0,
        reverse: true,
    };
    let mut frozen_clip = media_clip("frozen", "v1", 10_000_000, 2_000_000, 3_000_000);
    frozen_clip.time_remap = TimeRemap::FreezeFrame {
        source_time_us: 1_500_000,
    };
    project.push_track(track_with(
        "v",
        TrackKind::Video,
        vec![curve_clip, reverse_clip, frozen_clip],
    ));
    let mut engine = ProjectEngine::new(project).unwrap();

    // SpeedCurve split inserts a boundary knot and advances the right source_in by S(cut).
    engine
        .apply(Transaction::new(
            "split curve",
            EditSource::Human,
            vec![EditCommand::SplitClip {
                clip_id: ClipId::from("curve"),
                at_us: 2_000_000,
            }],
        ))
        .unwrap();
    let left = engine
        .project()
        .find_clip(&ClipId::from("curve"))
        .unwrap()
        .2;
    let right = engine
        .project()
        .find_clip(&ClipId::from("curve_split_2000000"))
        .unwrap()
        .2;
    assert_eq!(left.source_in, 0);
    assert_eq!(right.source_in, 4_000_000);
    assert_eq!(left.duration, 2_000_000);
    assert_eq!(right.duration, 2_000_000);
    assert!(matches!(
        &left.time_remap,
        TimeRemap::SpeedCurve { curve, .. }
            if curve.points == vec![
                SpeedPoint { time_us: 0, speed: 1.0 },
                SpeedPoint { time_us: 2_000_000, speed: 3.0 },
            ]
    ));
    assert!(matches!(
        &right.time_remap,
        TimeRemap::SpeedCurve { curve, .. }
            if curve.points == vec![SpeedPoint { time_us: 0, speed: 3.0 }]
    ));
    engine.undo().unwrap();

    engine
        .apply(Transaction::new(
            "trim curve start",
            EditSource::Human,
            vec![EditCommand::TrimClip {
                clip_id: ClipId::from("curve"),
                edge: TrimEdge::Start,
                new_boundary: 1_000_000,
            }],
        ))
        .unwrap();
    let curve = engine
        .project()
        .find_clip(&ClipId::from("curve"))
        .unwrap()
        .2
        .clone();
    assert_eq!(curve.source_in, 1_500_000);
    assert_eq!(curve.duration, 3_000_000);
    assert!(matches!(
        &curve.time_remap,
        TimeRemap::SpeedCurve { curve, .. }
            if curve.points == vec![
                SpeedPoint { time_us: 0, speed: 2.0 },
                SpeedPoint { time_us: 1_000_000, speed: 3.0 },
            ]
    ));
    engine.undo().unwrap();

    engine
        .apply(Transaction::new(
            "trim curve end",
            EditSource::Human,
            vec![EditCommand::TrimClip {
                clip_id: ClipId::from("curve"),
                edge: TrimEdge::End,
                new_boundary: 3_000_000,
            }],
        ))
        .unwrap();
    let curve = engine
        .project()
        .find_clip(&ClipId::from("curve"))
        .unwrap()
        .2
        .clone();
    assert_eq!(curve.duration, 3_000_000);
    assert_eq!(curve.source_in, 0);
    assert!(matches!(
        &curve.time_remap,
        TimeRemap::SpeedCurve { curve, .. }
            if curve.points == vec![
                SpeedPoint { time_us: 0, speed: 1.0 },
                SpeedPoint { time_us: 2_000_000, speed: 3.0 },
            ]
    ));
    engine.undo().unwrap();

    // Reversed constant-speed split preserves the high end on the left half.
    engine
        .apply(Transaction::new(
            "split reversed",
            EditSource::Human,
            vec![EditCommand::SplitClip {
                clip_id: ClipId::from("rev"),
                at_us: 6_000_000,
            }],
        ))
        .unwrap();
    let left = engine.project().find_clip(&ClipId::from("rev")).unwrap().2;
    let right = engine
        .project()
        .find_clip(&ClipId::from("rev_split_6000000"))
        .unwrap()
        .2;
    assert_eq!(left.source_in, 6_000_000);
    assert_eq!(left.duration, 1_000_000);
    assert_eq!(right.source_in, 0);
    assert_eq!(right.duration, 3_000_000);
    assert_eq!(left.source_time_at(0), Some(8_000_000));
    assert_eq!(left.source_time_at(1_000_000), Some(6_000_000));
    assert_eq!(right.source_time_at(3_000_000), Some(0));
    engine.undo().unwrap();

    // Reversed end trim updates source_in from the fixed source_end; overlong trims clamp duration.
    engine
        .apply(Transaction::new(
            "trim reversed end",
            EditSource::Human,
            vec![EditCommand::TrimClip {
                clip_id: ClipId::from("rev"),
                edge: TrimEdge::End,
                new_boundary: 8_000_000,
            }],
        ))
        .unwrap();
    let rev = engine
        .project()
        .find_clip(&ClipId::from("rev"))
        .unwrap()
        .2
        .clone();
    assert_eq!(rev.duration, 3_000_000);
    assert_eq!(rev.source_in, 2_000_000);
    assert_eq!(rev.source_time_at(0), Some(8_000_000));
    assert_eq!(rev.source_time_at(3_000_000), Some(2_000_000));
    engine.undo().unwrap();
    engine
        .apply(Transaction::new(
            "overlong reversed trim",
            EditSource::Human,
            vec![EditCommand::TrimClip {
                clip_id: ClipId::from("rev"),
                edge: TrimEdge::End,
                new_boundary: 10_000_000,
            }],
        ))
        .unwrap();
    let rev = engine
        .project()
        .find_clip(&ClipId::from("rev"))
        .unwrap()
        .2
        .clone();
    assert_eq!(rev.duration, 4_000_000);
    assert_eq!(rev.source_in, 0);
    engine.undo().unwrap();

    // Freeze-frame split and trim preserve source_time_us and source_in.
    engine
        .apply(Transaction::new(
            "split frozen",
            EditSource::Human,
            vec![
                EditCommand::SplitClip {
                    clip_id: ClipId::from("frozen"),
                    at_us: 11_000_000,
                },
                EditCommand::SplitClip {
                    clip_id: ClipId::from("frozen_split_11000000"),
                    at_us: 12_000_000,
                },
            ],
        ))
        .unwrap();
    for id in [
        "frozen",
        "frozen_split_11000000",
        "frozen_split_11000000_split_12000000",
    ] {
        let clip = engine.project().find_clip(&ClipId::from(id)).unwrap().2;
        assert_eq!(
            clip.time_remap,
            TimeRemap::FreezeFrame {
                source_time_us: 1_500_000
            }
        );
        assert_eq!(clip.source_in, 2_000_000);
        assert_eq!(clip.source_time_at(0), Some(1_500_000));
        assert_eq!(clip.source_time_at(clip.duration), Some(1_500_000));
    }
    engine.undo().unwrap();

    // Setting via PropertyChange validates through the engine.
    engine
        .apply(Transaction::new(
            "set remap",
            EditSource::Human,
            vec![EditCommand::SetProperty {
                change: PropertyChange::TimeRemap {
                    clip_id: ClipId::from("frozen"),
                    value: TimeRemap::Constant {
                        speed: 0.5,
                        reverse: false,
                    },
                },
            }],
        ))
        .unwrap();
    let frozen = engine
        .project()
        .find_clip(&ClipId::from("frozen"))
        .unwrap()
        .2
        .clone();
    assert_eq!(
        frozen.time_remap,
        TimeRemap::Constant {
            speed: 0.5,
            reverse: false
        }
    );
    engine.undo().unwrap();
    let before = engine.project().clone();
    assert!(
        engine
            .apply(Transaction::new(
                "bad freeze",
                EditSource::Human,
                vec![EditCommand::SetProperty {
                    change: PropertyChange::TimeRemap {
                        clip_id: ClipId::from("frozen"),
                        value: TimeRemap::FreezeFrame {
                            source_time_us: 20_000_001,
                        },
                    },
                }],
            ))
            .is_err()
    );
    assert_eq!(engine.project(), &before);
}

#[test]
fn trim_speed_curve_mid_segment_preserves_curve_and_reverse_end() {
    let mut project = Project::new(CanvasSettings::default());
    project.insert_asset(video_asset("v1", 20_000_000));
    let mut forward = media_clip("fwd", "v1", 0, 0, 4_000_000);
    forward.time_remap = TimeRemap::SpeedCurve {
        curve: SpeedCurve {
            points: vec![
                SpeedPoint {
                    time_us: 0,
                    speed: 1.0,
                },
                SpeedPoint {
                    time_us: 2_000_000,
                    speed: 3.0,
                },
            ],
        },
        reverse: false,
    };
    let mut reversed = media_clip("rev", "v1", 5_000_000, 0, 4_000_000);
    reversed.time_remap = TimeRemap::SpeedCurve {
        curve: SpeedCurve {
            points: vec![
                SpeedPoint {
                    time_us: 0,
                    speed: 1.0,
                },
                SpeedPoint {
                    time_us: 2_000_000,
                    speed: 3.0,
                },
            ],
        },
        reverse: true,
    };
    project.push_track(track_with("v", TrackKind::Video, vec![forward, reversed]));
    let mut engine = ProjectEngine::new(project).unwrap();

    engine
        .apply(Transaction::new(
            "trim curve end inside ramp",
            EditSource::Human,
            vec![EditCommand::TrimClip {
                clip_id: ClipId::from("fwd"),
                edge: TrimEdge::End,
                new_boundary: 1_000_000,
            }],
        ))
        .unwrap();
    let forward = engine
        .project()
        .find_clip(&ClipId::from("fwd"))
        .unwrap()
        .2
        .clone();
    assert!(matches!(
        &forward.time_remap,
        TimeRemap::SpeedCurve { curve, .. }
            if curve.points == vec![
                SpeedPoint { time_us: 0, speed: 1.0 },
                SpeedPoint { time_us: 1_000_000, speed: 2.0 },
            ]
    ));
    assert_eq!(forward.source_end(), Some(1_500_000));
    engine.undo().unwrap();

    engine
        .apply(Transaction::new(
            "trim reversed curve end inside ramp",
            EditSource::Human,
            vec![EditCommand::TrimClip {
                clip_id: ClipId::from("rev"),
                edge: TrimEdge::End,
                new_boundary: 6_000_000,
            }],
        ))
        .unwrap();
    let reversed = engine
        .project()
        .find_clip(&ClipId::from("rev"))
        .unwrap()
        .2
        .clone();
    assert!(matches!(
        &reversed.time_remap,
        TimeRemap::SpeedCurve {
            curve,
            reverse: true
        } if curve.points == vec![
            SpeedPoint { time_us: 0, speed: 1.0 },
            SpeedPoint { time_us: 1_000_000, speed: 2.0 },
        ]
    ));
    assert_eq!(reversed.duration, 1_000_000);
    assert_eq!(reversed.source_in, 8_500_000);
    assert_eq!(reversed.source_end(), Some(10_000_000));
    assert_eq!(reversed.source_time_at(0), Some(10_000_000));
    assert_eq!(reversed.source_time_at(1_000_000), Some(8_500_000));
    engine.undo().unwrap();

    // Trimming exactly at the last knot does not duplicate it.
    engine
        .apply(Transaction::new(
            "trim curve at knot",
            EditSource::Human,
            vec![EditCommand::TrimClip {
                clip_id: ClipId::from("fwd"),
                edge: TrimEdge::End,
                new_boundary: 2_000_000,
            }],
        ))
        .unwrap();
    let forward = engine
        .project()
        .find_clip(&ClipId::from("fwd"))
        .unwrap()
        .2
        .clone();
    assert!(matches!(
        &forward.time_remap,
        TimeRemap::SpeedCurve { curve, .. }
            if curve.points == vec![
                SpeedPoint { time_us: 0, speed: 1.0 },
                SpeedPoint { time_us: 2_000_000, speed: 3.0 },
            ]
    ));
    assert_eq!(forward.source_end(), Some(4_000_000));
}

#[test]
fn crossfade_speed_curve_head_and_compound_clips() {
    let mut forward_left = media_clip("left", "a1", 0, 0, 1_000_000);
    let mut forward_right = media_clip("right", "a1", 1_000_000, 700_000, 1_000_000);
    forward_right.time_remap = TimeRemap::SpeedCurve {
        curve: SpeedCurve {
            points: vec![
                SpeedPoint {
                    time_us: 0,
                    speed: 1.0,
                },
                SpeedPoint {
                    time_us: 1_000_000,
                    speed: 3.0,
                },
            ],
        },
        reverse: false,
    };
    forward_left.audio.crossfade_out = Some(AudioCrossfade {
        next_clip_id: ClipId::from("right"),
        duration_us: 1_000_000,
        curve: Default::default(),
    });
    let forward = project_with_tracks(
        vec![audio_asset("a1", 10_000_000)],
        vec![track_with(
            "audio",
            TrackKind::Audio,
            vec![forward_left, forward_right],
        )],
        [],
    );
    assert!(forward.validate().is_ok());

    let mut reverse_left = media_clip("rleft", "a1", 0, 0, 1_000_000);
    let mut reverse_right = media_clip("rright", "a1", 1_000_000, 7_400_000, 1_000_000);
    reverse_right.time_remap = TimeRemap::SpeedCurve {
        curve: SpeedCurve {
            points: vec![
                SpeedPoint {
                    time_us: 0,
                    speed: 1.0,
                },
                SpeedPoint {
                    time_us: 1_000_000,
                    speed: 3.0,
                },
            ],
        },
        reverse: true,
    };
    reverse_left.audio.crossfade_out = Some(AudioCrossfade {
        next_clip_id: ClipId::from("rright"),
        duration_us: 1_000_000,
        curve: Default::default(),
    });
    let reverse = project_with_tracks(
        vec![audio_asset("a1", 10_000_000)],
        vec![track_with(
            "audio",
            TrackKind::Audio,
            vec![reverse_left, reverse_right],
        )],
        [],
    );
    assert!(reverse.validate().is_ok());

    // Compound audio clips keep valid crossfades across TrimClip repairs.
    let inner_timeline = Timeline {
        work_area: None,
        tracks: vec![Arc::new(track_with(
            "inner-audio",
            TrackKind::Audio,
            vec![media_clip("inner", "a1", 0, 0, 5_000_000)],
        ))],
    };
    let mut compound_left =
        Clip::new_compound(ClipId::from("ca"), CompoundId::from("c1"), 0, 0, 1_000_000);
    let compound_right = Clip::new_compound(
        ClipId::from("cb"),
        CompoundId::from("c1"),
        1_000_000,
        2_000_000,
        1_000_000,
    );
    compound_left.audio.crossfade_out = Some(AudioCrossfade {
        next_clip_id: ClipId::from("cb"),
        duration_us: 1_000_000,
        curve: Default::default(),
    });
    let compound_project = project_with_tracks(
        vec![audio_asset("a1", 10_000_000)],
        vec![track_with(
            "audio",
            TrackKind::Audio,
            vec![compound_left, compound_right],
        )],
        [(CompoundId::from("c1"), inner_timeline)],
    );
    let mut compound_engine = ProjectEngine::new(compound_project).unwrap();
    compound_engine
        .apply(Transaction::new(
            "trim compound right",
            EditSource::Human,
            vec![EditCommand::TrimClip {
                clip_id: ClipId::from("cb"),
                edge: TrimEdge::End,
                new_boundary: 1_500_000,
            }],
        ))
        .unwrap();
    let left = compound_engine
        .project()
        .find_clip(&ClipId::from("ca"))
        .unwrap()
        .2;
    assert_eq!(
        left.audio
            .crossfade_out
            .as_ref()
            .map(|fade| fade.duration_us),
        Some(1_000_000)
    );
}

#[test]
fn split_clip_keeps_link_group_on_left_only() {
    let mut project = Project::new(CanvasSettings::default());
    project.insert_asset(video_asset("v1", 10_000_000));
    let mut clip = media_clip("linked", "v1", 0, 0, 2_000_000);
    clip.link_group = Some(LinkGroupId::from("group-1"));
    project.push_track(track_with("v", TrackKind::Video, vec![clip]));
    let mut engine = ProjectEngine::new(project).unwrap();
    engine
        .apply(Transaction::new(
            "split linked clip",
            EditSource::Human,
            vec![EditCommand::SplitClip {
                clip_id: ClipId::from("linked"),
                at_us: 1_000_000,
            }],
        ))
        .unwrap();
    let left = engine
        .project()
        .find_clip(&ClipId::from("linked"))
        .unwrap()
        .2;
    let right = engine
        .project()
        .find_clip(&ClipId::from("linked_split_1000000"))
        .unwrap()
        .2;
    assert_eq!(left.link_group, Some(LinkGroupId::from("group-1")));
    assert_eq!(right.link_group, None);
    engine.undo().unwrap();
    assert_eq!(
        engine
            .project()
            .find_clip(&ClipId::from("linked"))
            .unwrap()
            .2
            .link_group,
        Some(LinkGroupId::from("group-1"))
    );
}

#[test]
fn overwrite_ranges_are_atomic() {
    for (start, duration, expected) in [
        (0, 40, vec![(0, 40)]),
        (0, 15, vec![(0, 15), (15, 30)]),
        (20, 20, vec![(10, 20), (20, 40)]),
        (15, 5, vec![(10, 15), (15, 20), (20, 30)]),
    ] {
        let p = simple_project(text_clip("old", 10, 20), TrackKind::OverlayText, vec![]);
        let mut e = ProjectEngine::new(p.clone()).unwrap();
        e.apply(Transaction::new(
            "paste",
            EditSource::Human,
            vec![EditCommand::OverwriteClip {
                track_id: "t1".into(),
                clip: Box::new(text_clip("new", start, duration)),
            }],
        ))
        .unwrap();
        assert_eq!(
            e.project().timeline.tracks[0]
                .clips
                .iter()
                .map(|c| (c.timeline_start, c.timeline_end()))
                .collect::<Vec<_>>(),
            expected
        );
        e.undo().unwrap();
        assert_eq!(e.project(), &p);
        e.redo().unwrap();
    }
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
fn duplicate_clips_refreshes_ids_groups_and_resets_crossfades() {
    let mut a = media_clip("a", "a1", 0, 0, 1_000_000);
    a.link_group = Some("pair".into());
    a.effects.push(Effect::new(
        EffectId::from("fx_a"),
        EffectKind::color_grade(),
    ));
    a.audio.crossfade_out = Some(AudioCrossfade {
        next_clip_id: ClipId::from("b"),
        duration_us: 1_000_000,
        curve: Default::default(),
    });
    let mut b = media_clip("b", "a1", 1_000_000, 700_000, 1_000_000);
    b.link_group = Some("pair".into());
    let mut source = track_with("src", TrackKind::Audio, vec![a, b]);
    source.locked = true;
    let target = track_with("dst", TrackKind::Audio, vec![]);
    let project = project_with_tracks(
        vec![audio_asset("a1", 10_000_000)],
        vec![source, target],
        [],
    );
    project.validate().unwrap();
    let original = project.clone();
    let mut engine = ProjectEngine::new(project).unwrap();
    let dup = |delta_us| {
        Transaction::new(
            "duplicate",
            EditSource::Human,
            vec![EditCommand::DuplicateClips {
                clip_ids: vec!["a".into(), "b".into()],
                delta_us,
                target_track_offset: 1,
            }],
        )
    };
    engine.apply(dup(3_000_000)).unwrap();
    let source_track = &engine.project().timeline.tracks[0];
    let target_track = &engine.project().timeline.tracks[1];
    assert!(source_track.locked);
    assert_eq!(source_track.clips.len(), 2);
    assert_eq!(
        source_track.clips[0]
            .audio
            .crossfade_out
            .as_ref()
            .unwrap()
            .next_clip_id,
        ClipId::from("b")
    );
    assert_eq!(source_track.clips[0].id, ClipId::from("a"));
    assert_eq!(source_track.clips[0].effects[0].id, EffectId::from("fx_a"));
    assert_eq!(target_track.clips.len(), 2);
    assert_eq!(target_track.clips[0].timeline_start, 3_000_000);
    assert_eq!(target_track.clips[1].timeline_start, 4_000_000);
    assert_ne!(target_track.clips[0].id, ClipId::from("a"));
    assert_ne!(target_track.clips[1].id, ClipId::from("b"));
    assert_ne!(target_track.clips[0].effects[0].id, EffectId::from("fx_a"));
    assert!(
        target_track
            .clips
            .iter()
            .all(|clip| clip.audio.crossfade_out.is_none())
    );
    let copy_group = target_track.clips[0].link_group.clone().unwrap();
    assert_eq!(target_track.clips[1].link_group, Some(copy_group.clone()));
    assert_ne!(copy_group, LinkGroupId::from("pair"));

    engine
        .apply(Transaction::new(
            "lock target",
            EditSource::Human,
            vec![EditCommand::SetProperty {
                change: PropertyChange::TrackLocked {
                    track_id: "dst".into(),
                    locked: true,
                },
            }],
        ))
        .unwrap();
    let locked_revision = engine.project().clone();
    assert!(engine.apply(dup(6_000_000)).is_err());
    assert_eq!(engine.project(), &locked_revision);
    engine.undo().unwrap();
    assert!(
        engine
            .apply(Transaction::new(
                "duplicate overlap",
                EditSource::Human,
                vec![EditCommand::DuplicateClips {
                    clip_ids: vec!["a".into()],
                    delta_us: 3_000_000,
                    target_track_offset: 1,
                }],
            ))
            .is_err()
    );
    engine.undo().unwrap();
    assert_eq!(engine.project(), &original);
    engine.redo().unwrap();
    assert_eq!(engine.project().timeline.tracks[1].clips.len(), 2);
}

#[test]
fn duplicate_clips_rejects_incompatible_and_out_of_range_tracks() {
    let source = track_with(
        "audio",
        TrackKind::Audio,
        vec![media_clip("a", "a1", 0, 0, 1_000_000)],
    );
    let video = track_with("video", TrackKind::Video, vec![]);
    let project = project_with_tracks(vec![audio_asset("a1", 10_000_000)], vec![source, video], []);
    let mut engine = ProjectEngine::new(project.clone()).unwrap();
    for offset in [1, 2, -1, i32::MIN, i32::MAX] {
        assert!(
            engine
                .apply(Transaction::new(
                    "duplicate invalid target",
                    EditSource::Human,
                    vec![EditCommand::DuplicateClips {
                        clip_ids: vec!["a".into()],
                        delta_us: 2_000_000,
                        target_track_offset: offset,
                    }],
                ))
                .is_err(),
            "offset {offset} must be rejected"
        );
    }
    assert_eq!(engine.project(), &project);
}

#[test]
fn overwrite_clip_clears_transitions_and_crossfades() {
    let a = media_clip("a", "v1", 0, 2_000_000, 2_000_000);
    let b = media_clip("b", "v1", 2_000_000, 5_000_000, 2_000_000);
    let mut track = track_with("v", TrackKind::Video, vec![a, b]);
    track.transitions.push(Transition {
        id: kerframe_core::TransitionId::from("tr"),
        left_clip_id: ClipId::from("a"),
        right_clip_id: ClipId::from("b"),
        kind: TransitionKind::CrossDissolve,
        duration_us: 1_000_000,
        alignment: TransitionAlignment::Center,
        params: TransitionParams::CrossDissolve,
    });
    let project = project_with_tracks(vec![video_asset("v1", 10_000_000)], vec![track], []);
    project.validate().unwrap();
    let original = project.clone();
    let mut engine = ProjectEngine::new(project).unwrap();
    let mut inserted = media_clip("new", "v1", 1_500_000, 1_000_000, 1_000_000);
    inserted.audio.crossfade_out = Some(AudioCrossfade {
        next_clip_id: ClipId::from("x"),
        duration_us: 100_000,
        curve: Default::default(),
    });
    engine
        .apply(Transaction::new(
            "overwrite",
            EditSource::Human,
            vec![EditCommand::OverwriteClip {
                track_id: "v".into(),
                clip: Box::new(inserted),
            }],
        ))
        .unwrap();
    let track = &engine.project().timeline.tracks[0];
    let spans = track
        .clips
        .iter()
        .map(|clip| (clip.id.clone(), clip.timeline_start, clip.timeline_end()))
        .collect::<Vec<_>>();
    assert_eq!(
        spans,
        vec![
            (ClipId::from("a"), 0, 1_500_000),
            (ClipId::from("new"), 1_500_000, 2_500_000),
            (ClipId::from("b"), 2_500_000, 4_000_000),
        ]
    );
    assert!(track.transitions.is_empty());
    assert!(track.clips[1].audio.crossfade_out.is_none());
    engine.undo().unwrap();
    assert_eq!(engine.project(), &original);
}

#[test]
fn overwrite_preserves_valid_unaffected_transition_and_clears_broken_audio_crossfade() {
    let a = media_clip("a", "v1", 0, 2_000_000, 2_000_000);
    let b = media_clip("b", "v1", 2_000_000, 5_000_000, 2_000_000);
    let c = media_clip("c", "v1", 4_000_000, 5_000_000, 2_000_000);
    let mut track = track_with("v", TrackKind::Video, vec![a, b, c]);
    track.transitions.push(Transition {
        id: kerframe_core::TransitionId::from("ab"),
        left_clip_id: ClipId::from("a"),
        right_clip_id: ClipId::from("b"),
        kind: TransitionKind::CrossDissolve,
        duration_us: 1_000_000,
        alignment: TransitionAlignment::Center,
        params: TransitionParams::CrossDissolve,
    });
    let project = project_with_tracks(vec![video_asset("v1", 10_000_000)], vec![track], []);
    project.validate().unwrap();
    let mut engine = ProjectEngine::new(project).unwrap();
    engine
        .apply(Transaction::new(
            "overwrite b tail",
            EditSource::Human,
            vec![EditCommand::OverwriteClip {
                track_id: "v".into(),
                clip: Box::new(media_clip("new", "v1", 3_000_000, 1_000_000, 900_000)),
            }],
        ))
        .unwrap();
    let track = &engine.project().timeline.tracks[0];
    assert_eq!(track.transitions.len(), 1);
    assert_eq!(track.transitions[0].id.as_str(), "ab");
    assert_eq!(
        track
            .clips
            .iter()
            .map(|clip| (clip.id.as_str(), clip.timeline_start, clip.timeline_end()))
            .collect::<Vec<_>>(),
        vec![
            ("a", 0, 2_000_000),
            ("b", 2_000_000, 3_000_000),
            ("new", 3_000_000, 3_900_000),
            ("b_split_3900000", 3_900_000, 4_000_000),
            ("c", 4_000_000, 6_000_000),
        ]
    );

    // Overwriting the start of B breaks A's crossfade into B and must clear it.
    let mut a = media_clip("a", "a1", 0, 1_000_000, 2_000_000);
    a.audio.crossfade_out = Some(AudioCrossfade {
        next_clip_id: ClipId::from("b"),
        duration_us: 1_000_000,
        curve: Default::default(),
    });
    let mut b = media_clip("b", "a1", 2_000_000, 5_000_000, 2_000_000);
    b.audio.crossfade_out = None;
    let audio = track_with("audio", TrackKind::Audio, vec![a, b]);
    let project = project_with_tracks(vec![audio_asset("a1", 10_000_000)], vec![audio], []);
    project.validate().unwrap();
    let mut engine = ProjectEngine::new(project).unwrap();
    engine
        .apply(Transaction::new(
            "overwrite b start",
            EditSource::Human,
            vec![EditCommand::OverwriteClip {
                track_id: "audio".into(),
                clip: Box::new(media_clip("new", "a1", 2_000_000, 0, 500_000)),
            }],
        ))
        .unwrap();
    let track = &engine.project().timeline.tracks[0];
    let a = track
        .clips
        .iter()
        .find(|clip| clip.id.as_str() == "a")
        .unwrap();
    assert!(a.audio.crossfade_out.is_none());
    assert_eq!(
        track
            .clips
            .iter()
            .map(|clip| (clip.id.as_str(), clip.timeline_start, clip.timeline_end()))
            .collect::<Vec<_>>(),
        vec![
            ("a", 0, 2_000_000),
            ("new", 2_000_000, 2_500_000),
            ("b", 2_500_000, 4_000_000),
        ]
    );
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

#[test]
fn clamp_trim_boundary_handles_neighbors_source_limit_and_max_time() {
    let neighbor_project = project_with_tracks(
        vec![],
        vec![track_with(
            "t1",
            TrackKind::OverlayText,
            vec![
                text_clip("a", 0, 1_000),
                text_clip("b", 1_000, 2_000),
                text_clip("c", 4_000, 1_000),
            ],
        )],
        [],
    );
    let (start, clip) = neighbor_project
        .clamp_trim_boundary(&ClipId::from("b"), TrimEdge::Start, 0)
        .unwrap();
    assert_eq!(start, 1_000);
    assert_eq!(clip.timeline_start, 1_000);
    let (end, clip) = neighbor_project
        .clamp_trim_boundary(&ClipId::from("b"), TrimEdge::End, 100_000)
        .unwrap();
    assert_eq!(end, 4_000);
    assert_eq!(clip.timeline_end(), 4_000);

    let source_project = simple_project(
        media_clip("m", "v1", 0, 2_000_000, 2_000_000),
        TrackKind::Video,
        vec![video_asset("v1", 10_000_000)],
    );
    let (end, clip) = source_project
        .clamp_trim_boundary(&ClipId::from("m"), TrimEdge::End, i64::MAX)
        .unwrap();
    assert_eq!(end, 8_000_000);
    assert_eq!(clip.duration, 8_000_000);
    assert_eq!(clip.timeline_end(), 8_000_000);
}

#[test]
fn timeline_snapshot_diff_and_overwrite_retirement() {
    use kerframe_core::ProjectEvent;
    let project = project_with_tracks(
        vec![],
        vec![
            track_with("t", TrackKind::OverlayText, vec![text_clip("old", 0, 10)]),
            track_with("audio", TrackKind::Audio, vec![]),
        ],
        [],
    );
    let mut engine = ProjectEngine::new(project).unwrap();
    let tx = |command| Transaction::new("edit", EditSource::Human, vec![command]);
    let changes = |event| match event {
        ProjectEvent::TransactionApplied {
            changed_entities, ..
        }
        | ProjectEvent::Undone {
            changed_entities, ..
        }
        | ProjectEvent::Redone {
            changed_entities, ..
        } => changed_entities,
        _ => panic!("expected edit event"),
    };
    let overwrite = |id| {
        tx(EditCommand::OverwriteClip {
            track_id: "t".into(),
            clip: Box::new(text_clip(id, 0, 10)),
        })
    };
    let diff = changes(engine.apply(overwrite("new")).unwrap().event);
    assert_eq!(diff.clips, [ClipId::from("new"), ClipId::from("old")]);
    assert_eq!(diff.tracks, [TrackId::from("t")]);
    for round in 0..2 {
        if round == 1 {
            engine.undo().unwrap();
            engine.redo().unwrap();
        }
        assert!(
            matches!(engine.apply(overwrite("old")),Err(CoreError::DuplicateId{kind:"clip",id}) if id=="old")
        );
    }
    let diff = changes(
        engine
            .apply(tx(EditCommand::DuplicateClips {
                clip_ids: vec!["new".into()],
                delta_us: 10,
                target_track_offset: 0,
            }))
            .unwrap()
            .event,
    );
    assert_eq!(diff.tracks, [TrackId::from("t")]);
    assert_eq!(
        diff.clips,
        [engine.project().timeline.tracks[0].clips[1].id.clone()]
    );
    let area = tx(EditCommand::SetWorkArea {
        range: Some((0, 10)),
    });
    assert!(changes(engine.apply(area).unwrap().event).work_area_changed);
    assert!(changes(engine.undo().unwrap().event).work_area_changed);
    assert!(changes(engine.redo().unwrap().event).work_area_changed);
    for (id, change) in [
        (
            "audio",
            PropertyChange::TrackGain {
                track_id: "audio".into(),
                gain_db: -3.0,
            },
        ),
        (
            "t",
            PropertyChange::TrackColor {
                track_id: "t".into(),
                color: Some(TrackColor::Teal),
            },
        ),
        (
            "t",
            PropertyChange::TrackHidden {
                track_id: "t".into(),
                hidden: true,
            },
        ),
        (
            "t",
            PropertyChange::TrackLocked {
                track_id: "t".into(),
                locked: true,
            },
        ),
    ] {
        let diff = changes(
            engine
                .apply(tx(EditCommand::SetProperty { change }))
                .unwrap()
                .event,
        );
        assert_eq!(diff.tracks, [TrackId::from(id)]);
        assert!(!diff.work_area_changed);
    }
}
