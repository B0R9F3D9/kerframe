//! Basic integration tests for `kerframe-core`: project validation, JSON round-trips, atomic
//! transactions, undo/redo, split/trim behaviour, effects, shared DTO serialization and
//! keyframe interpolation.
use kerframe_core::export::{
    EncoderInfo, EncoderKind, ExportCommand, ExportConfig, ExportStage, ExportStatus, RateControl,
};
use kerframe_core::media::{AudioPeak, AudioPeaks};
use kerframe_core::{
    Animated, AnimatedProperty, AnimatedValue, Asset, AssetId, AssetKind, AssetMetadata,
    AssetStatus, AudioStreamInfo, CanvasSettings, Clip, ClipId, CoreError, Crop, EditCommand,
    EditSource, Effect, EffectId, EffectKind, Interpolation, Keyframe, LayerParam, PixelFormat,
    Project, ProjectEngine, ProjectEvent, Rational, TextClipData, TextStyle, Track, TrackId,
    TrackKind, Transaction, TrimEdge, Vec2, WordTiming, from_json_str, online_asset,
    to_json_string,
};

fn video_metadata(duration_us: i64) -> AssetMetadata {
    AssetMetadata {
        duration_us,
        width: 640,
        height: 360,
        fps: Some(Rational::new(30, 1)),
        pixel_format: PixelFormat::Yuv420p,
        video_codec: Some("h264".to_owned()),
        ..AssetMetadata::default()
    }
}

fn audio_metadata(duration_us: i64) -> AssetMetadata {
    AssetMetadata {
        duration_us,
        audio_streams: vec![AudioStreamInfo {
            stream_index: 1,
            codec: "aac".to_owned(),
            sample_rate: 48_000,
            channels: 2,
            language: None,
        }],
        ..AssetMetadata::default()
    }
}

fn video_asset(id: &str, duration_us: i64) -> Asset {
    online_asset(Asset::new(
        AssetId::from(id),
        AssetKind::Video,
        format!("{id}.mp4"),
        format!("/media/{id}.mp4"),
        video_metadata(duration_us),
    ))
}

fn canvas() -> CanvasSettings {
    CanvasSettings {
        width: 640,
        height: 360,
        fps: Rational::new(30, 1),
        sample_rate: 48_000,
        color_space: kerframe_core::ColorSpace::Bt709,
    }
}

fn tx(label: &str, commands: Vec<EditCommand>) -> Transaction {
    Transaction::new(label, EditSource::Human, commands)
}

#[expect(
    clippy::unwrap_used,
    reason = "test setup helper is only called from #[test] functions"
)]
fn engine_with_video() -> (ProjectEngine, Project) {
    let mut engine = ProjectEngine::new(Project::new(canvas())).unwrap();
    engine
        .apply(tx(
            "setup",
            vec![
                EditCommand::AddAsset {
                    asset: video_asset("v1", 10_000_000),
                },
                EditCommand::AddTrack {
                    track: Track::new(TrackId::from("t1"), TrackKind::Video, "V1"),
                },
            ],
        ))
        .unwrap();
    let project = engine.project().clone();
    (engine, project)
}

#[test]
fn project_serialization_roundtrip_and_status_skip() {
    let (mut engine, _) = engine_with_video();
    engine
        .apply(tx(
            "add clip",
            vec![EditCommand::AddClip {
                track_id: TrackId::from("t1"),
                clip: Box::new(Clip::new_media(
                    ClipId::from("c1"),
                    AssetId::from("v1"),
                    0,
                    0,
                    2_000_000,
                )),
            }],
        ))
        .unwrap();
    let json = to_json_string(engine.project()).unwrap();
    assert!(!json.contains("\"status\""));
    assert!(json.contains("\"schema_version\": 1"));

    let parsed = from_json_str(&json).unwrap();
    assert_eq!(
        parsed.assets.get(&AssetId::from("v1")).unwrap().status,
        AssetStatus::MissingMedia
    );
    assert_eq!(to_json_string(&parsed).unwrap(), json);

    let mut wrong = engine.project().clone();
    wrong.schema_version = 2;
    assert!(matches!(
        wrong.validate(),
        Err(CoreError::InvalidSchemaVersion { found: 2, .. })
    ));
}

#[test]
fn apply_is_atomic_and_undo_redo_restore_history() {
    let (mut engine, _) = engine_with_video();
    let events = engine.subscribe();
    let before = engine.project().clone();

    let error = engine
        .apply(tx(
            "bad transaction",
            vec![
                EditCommand::AddClip {
                    track_id: TrackId::from("t1"),
                    clip: Box::new(Clip::new_media(
                        ClipId::from("ok"),
                        AssetId::from("v1"),
                        0,
                        0,
                        1_000_000,
                    )),
                },
                EditCommand::AddClip {
                    track_id: TrackId::from("t1"),
                    clip: Box::new(Clip::new_media(
                        ClipId::from("overlap"),
                        AssetId::from("v1"),
                        500_000,
                        0,
                        1_000_000,
                    )),
                },
            ],
        ))
        .unwrap_err();
    assert!(matches!(error, CoreError::Overlap { .. }));
    assert_eq!(engine.project(), &before);
    assert_eq!(engine.revision(), 1);
    assert!(events.try_recv().is_err());

    engine
        .apply(tx(
            "add clip",
            vec![EditCommand::AddClip {
                track_id: TrackId::from("t1"),
                clip: Box::new(Clip::new_media(
                    ClipId::from("c1"),
                    AssetId::from("v1"),
                    0,
                    0,
                    1_000_000,
                )),
            }],
        ))
        .unwrap();
    let after_apply = engine.project().clone();
    let notification = events.try_recv().unwrap();
    assert!(matches!(
        notification.event,
        ProjectEvent::TransactionApplied { revision: 2, .. }
    ));
    assert_eq!(engine.undo_depth(), 2);

    let undone = engine.undo().unwrap();
    assert!(matches!(
        undone.event,
        ProjectEvent::Undone { revision: 3, .. }
    ));
    assert!(engine.project().find_clip(&ClipId::from("c1")).is_none());
    assert_eq!(engine.redo_depth(), 1);

    let redone = engine.redo().unwrap();
    assert!(matches!(
        redone.event,
        ProjectEvent::Redone { revision: 4, .. }
    ));
    assert_eq!(engine.project(), &after_apply);
    assert!(engine.undo().is_ok());
    assert!(engine.redo().is_ok());
}

#[test]
fn split_and_trim_text_and_video_clips() {
    let mut engine = ProjectEngine::new(Project::new(canvas())).unwrap();
    engine
        .apply(tx(
            "setup",
            vec![
                EditCommand::AddAsset {
                    asset: video_asset("v1", 5_000_000),
                },
                EditCommand::AddTrack {
                    track: Track::new(TrackId::from("v1"), TrackKind::Video, "V1"),
                },
                EditCommand::AddTrack {
                    track: Track::new(TrackId::from("txt"), TrackKind::OverlayText, "Text"),
                },
                EditCommand::AddClip {
                    track_id: TrackId::from("v1"),
                    clip: Box::new(Clip::new_media(
                        ClipId::from("c1"),
                        AssetId::from("v1"),
                        0,
                        0,
                        4_000_000,
                    )),
                },
                EditCommand::AddClip {
                    track_id: TrackId::from("txt"),
                    clip: Box::new(Clip::new_text(
                        ClipId::from("sub"),
                        TextClipData {
                            text: "hello brave world".to_owned(),
                            style: TextStyle::default(),
                            words: vec![
                                WordTiming {
                                    text: "hello".to_owned(),
                                    start_us: 0,
                                    end_us: 400_000,
                                },
                                WordTiming {
                                    text: "brave".to_owned(),
                                    start_us: 400_000,
                                    end_us: 1_200_000,
                                },
                                WordTiming {
                                    text: "world".to_owned(),
                                    start_us: 1_200_000,
                                    end_us: 2_000_000,
                                },
                            ],
                        },
                        0,
                        2_000_000,
                    )),
                },
            ],
        ))
        .unwrap();

    engine
        .apply(tx(
            "keyframes",
            vec![
                EditCommand::AddKeyframe {
                    clip_id: ClipId::from("c1"),
                    property: AnimatedProperty::TransformPosition,
                    keyframe: Keyframe::new(
                        0,
                        AnimatedValue::Vec2(Vec2::new(-2.5, 3.0)),
                        Interpolation::Linear,
                    ),
                },
                EditCommand::AddKeyframe {
                    clip_id: ClipId::from("c1"),
                    property: AnimatedProperty::TransformPosition,
                    keyframe: Keyframe::new(
                        4_000_000,
                        AnimatedValue::Vec2(Vec2::new(1.0, -1.0)),
                        Interpolation::Linear,
                    ),
                },
            ],
        ))
        .unwrap();

    engine
        .apply(tx(
            "split video",
            vec![EditCommand::SplitClip {
                clip_id: ClipId::from("c1"),
                at_us: 1_000_000,
            }],
        ))
        .unwrap();
    let project = engine.project();
    let (_, _, left) = project.find_clip(&ClipId::from("c1")).unwrap();
    assert_eq!(left.duration, 1_000_000);
    let (_, _, right) = project
        .find_clip(&ClipId::from("c1_split_1000000"))
        .unwrap();
    assert_eq!(right.timeline_start, 1_000_000);
    assert_eq!(right.source_in, 1_000_000);
    assert_eq!(right.duration, 3_000_000);
    // Boundary keyframe at the cut with interpolated value: -2.5 + (1.0 - -2.5) * 0.25 = -1.625
    let left_pos = left.transform.position.sample(500_000);
    assert!((left_pos.x - -2.0625).abs() < 1e-4);
    let right_pos = right.transform.position.sample(0);
    assert!((right_pos.x - -1.625).abs() < 1e-4);

    engine
        .apply(tx(
            "split subtitle",
            vec![EditCommand::SplitClip {
                clip_id: ClipId::from("sub"),
                at_us: 1_000_000,
            }],
        ))
        .unwrap();
    let project = engine.project();
    let (_, _, left_sub) = project.find_clip(&ClipId::from("sub")).unwrap();
    let (_, _, right_sub) = project
        .find_clip(&ClipId::from("sub_split_1000000"))
        .unwrap();
    assert_eq!(left_sub.text.as_ref().unwrap().words.len(), 2);
    assert_eq!(left_sub.text.as_ref().unwrap().words[1].end_us, 1_000_000);
    assert_eq!(right_sub.text.as_ref().unwrap().words[0].text, "brave");
    assert_eq!(right_sub.text.as_ref().unwrap().words[0].start_us, 0);
    assert_eq!(right_sub.text.as_ref().unwrap().words[0].end_us, 200_000);

    engine
        .apply(tx(
            "trim subtitle",
            vec![EditCommand::TrimClip {
                clip_id: ClipId::from("sub"),
                edge: TrimEdge::Start,
                new_boundary: 200_000,
            }],
        ))
        .unwrap();
    let project = engine.project();
    let (_, _, trimmed) = project.find_clip(&ClipId::from("sub")).unwrap();
    assert_eq!(trimmed.timeline_start, 200_000);
    assert_eq!(trimmed.source_in, 0);
    assert_eq!(trimmed.duration, 800_000);
    assert_eq!(trimmed.text.as_ref().unwrap().words[0].start_us, 0);
    assert_eq!(trimmed.text.as_ref().unwrap().words[0].end_us, 200_000);

    engine
        .apply(tx(
            "trim video start",
            vec![EditCommand::TrimClip {
                clip_id: ClipId::from("c1_split_1000000"),
                edge: TrimEdge::Start,
                new_boundary: 1_500_000,
            }],
        ))
        .unwrap();
    let (_, _, trimmed_video) = engine
        .project()
        .find_clip(&ClipId::from("c1_split_1000000"))
        .unwrap();
    assert_eq!(trimmed_video.source_in, 1_500_000);
    assert_eq!(trimmed_video.duration, 2_500_000);

    for _ in 0..4 {
        engine.undo().unwrap();
    }
    assert!(engine.undo().is_ok());
    assert!(
        engine
            .project()
            .find_clip(&ClipId::from("c1_split_1000000"))
            .is_none()
    );
    assert_eq!(engine.redo_depth(), 5);
}

#[test]
fn effects_properties_subtitles_and_assets() {
    let mut engine = ProjectEngine::new(Project::new(canvas())).unwrap();
    engine
        .apply(tx(
            "setup",
            vec![
                EditCommand::AddAsset {
                    asset: video_asset("v1", 2_000_000),
                },
                EditCommand::AddAsset {
                    asset: online_asset(Asset::new(
                        AssetId::from("a1"),
                        AssetKind::Audio,
                        "a1.wav",
                        "/media/a1.wav",
                        audio_metadata(3_000_000),
                    )),
                },
                EditCommand::AddTrack {
                    track: Track::new(TrackId::from("v1"), TrackKind::Video, "V1"),
                },
                EditCommand::AddTrack {
                    track: Track::new(TrackId::from("a1"), TrackKind::Audio, "A1"),
                },
                EditCommand::AddTrack {
                    track: Track::new(TrackId::from("subs"), TrackKind::OverlayText, "Subs"),
                },
                EditCommand::AddClip {
                    track_id: TrackId::from("v1"),
                    clip: Box::new(Clip::new_media(
                        ClipId::from("c1"),
                        AssetId::from("v1"),
                        0,
                        0,
                        2_000_000,
                    )),
                },
            ],
        ))
        .unwrap();

    let effect = Effect::new(
        EffectId::from("blur1"),
        EffectKind::DualKawaseBlur {
            radius: Animated::Static(3.0),
        },
    );
    engine
        .apply(tx(
            "effects",
            vec![
                EditCommand::AddEffect {
                    clip_id: ClipId::from("c1"),
                    effect: effect.clone(),
                    index: None,
                },
                EditCommand::AddEffect {
                    clip_id: ClipId::from("c1"),
                    effect: Effect::new(
                        EffectId::from("shadow1"),
                        EffectKind::DropShadow {
                            offset_x: Animated::Static(4.0),
                            offset_y: Animated::Static(4.0),
                            blur: Animated::Static(8.0),
                            opacity: Animated::Static(0.5),
                        },
                    ),
                    index: None,
                },
                EditCommand::SetProperty {
                    change: kerframe_core::PropertyChange::Opacity {
                        clip_id: ClipId::from("c1"),
                        value: 0.75,
                    },
                },
                EditCommand::SetProperty {
                    change: kerframe_core::PropertyChange::LayerParam {
                        clip_id: ClipId::from("c1"),
                        param: LayerParam::CornerRadius,
                        value: 0.2,
                    },
                },
                EditCommand::SetProperty {
                    change: kerframe_core::PropertyChange::Crop {
                        clip_id: ClipId::from("c1"),
                        value: Crop {
                            left: 0.1,
                            right: 0.1,
                            top: 0.0,
                            bottom: 0.0,
                        },
                    },
                },
            ],
        ))
        .unwrap();
    let (_, _, clip) = engine.project().find_clip(&ClipId::from("c1")).unwrap();
    assert_eq!(clip.effects.len(), 2);
    assert_eq!(clip.transform.opacity.sample(0), 0.75);
    assert_eq!(clip.crop.left, 0.1);

    engine
        .apply(tx(
            "reorder",
            vec![EditCommand::ReorderEffect {
                clip_id: ClipId::from("c1"),
                effect_id: EffectId::from("shadow1"),
                new_index: 0,
            }],
        ))
        .unwrap();
    let (_, _, clip) = engine.project().find_clip(&ClipId::from("c1")).unwrap();
    assert_eq!(clip.effects[0].id, EffectId::from("shadow1"));
    assert_eq!(clip.effects[0], {
        let mut expected = Effect::new(
            EffectId::from("shadow1"),
            EffectKind::DropShadow {
                offset_x: Animated::Static(4.0),
                offset_y: Animated::Static(4.0),
                blur: Animated::Static(8.0),
                opacity: Animated::Static(0.5),
            },
        );
        expected.enabled = true;
        expected
    });
    assert_eq!(effect.id, EffectId::from("blur1"));

    engine
        .apply(tx(
            "remove effect",
            vec![EditCommand::RemoveEffect {
                clip_id: ClipId::from("c1"),
                effect_id: EffectId::from("shadow1"),
            }],
        ))
        .unwrap();
    engine.undo().unwrap();
    let (_, _, clip) = engine.project().find_clip(&ClipId::from("c1")).unwrap();
    assert_eq!(clip.effects[0].id, EffectId::from("shadow1"));

    // Referenced asset cannot be removed.
    let error = engine
        .apply(tx(
            "remove asset",
            vec![EditCommand::RemoveAsset {
                asset_id: AssetId::from("v1"),
            }],
        ))
        .unwrap_err();
    assert!(matches!(error, CoreError::Validation(_)));

    // Audio stream selection validates against metadata.
    let mut audio_clip = Clip::new_media(ClipId::from("ac1"), AssetId::from("a1"), 0, 0, 1_000_000);
    audio_clip.audio.stream_index = 1;
    engine
        .apply(tx(
            "audio clip",
            vec![EditCommand::AddClip {
                track_id: TrackId::from("a1"),
                clip: Box::new(audio_clip),
            }],
        ))
        .unwrap();
    assert!(
        engine
            .apply(tx(
                "bad stream",
                vec![EditCommand::SetProperty {
                    change: kerframe_core::PropertyChange::AudioStreamIndex {
                        clip_id: ClipId::from("ac1"),
                        stream_index: 9,
                    },
                }],
            ))
            .is_err()
    );

    engine
        .apply(tx(
            "subtitles",
            vec![EditCommand::ImportSubtitles {
                track_id: TrackId::from("subs"),
                clips: vec![Clip::new_text(
                    ClipId::from("s1"),
                    TextClipData::plain("hi"),
                    1_000_000,
                    500_000,
                )],
            }],
        ))
        .unwrap();
    assert!(engine.project().find_clip(&ClipId::from("s1")).is_some());

    // Relink updates path/metadata and restores Online status.
    {
        let mut project = engine.project().clone();
        let asset = project.assets.get_mut(&AssetId::from("a1")).unwrap();
        asset.status = AssetStatus::MissingMedia;
        engine.load_project(project).unwrap();
    }
    engine
        .apply(tx(
            "relink",
            vec![EditCommand::RelinkAsset {
                asset_id: AssetId::from("a1"),
                relative_path: "new/a1.wav".to_owned(),
                fallback_absolute_path: "/new/a1.wav".to_owned(),
                metadata: audio_metadata(3_000_000),
            }],
        ))
        .unwrap();
    let asset = engine.project().assets.get(&AssetId::from("a1")).unwrap();
    assert_eq!(asset.status, AssetStatus::Online);
    assert_eq!(asset.relative_path, "new/a1.wav");
    engine.undo().unwrap();
    let asset = engine.project().assets.get(&AssetId::from("a1")).unwrap();
    assert_eq!(asset.status, AssetStatus::MissingMedia);
}

#[test]
fn shared_dto_serde_roundtrip() {
    let config = ExportConfig {
        output_path: "out.mp4".to_owned(),
        rate_control: RateControl::Crf { value: 18.0 },
        ..ExportConfig::default()
    };
    let json = serde_json::to_string(&config).unwrap();
    let parsed: ExportConfig = serde_json::from_str(&json).unwrap();
    assert_eq!(config, parsed);

    let command = ExportCommand::StartExport(config);
    let json = serde_json::to_string(&command).unwrap();
    assert_eq!(
        serde_json::from_str::<ExportCommand>(&json).unwrap(),
        command
    );
    let cancel_json = serde_json::to_string(&ExportCommand::CancelExport).unwrap();
    assert_eq!(
        serde_json::from_str::<ExportCommand>(&cancel_json).unwrap(),
        ExportCommand::CancelExport
    );

    let status = ExportStatus {
        job_id: "job-1".to_owned(),
        stage: ExportStage::Rendering,
        progress: 0.5,
        total_frames: 30,
        ..ExportStatus::default()
    };
    let json = serde_json::to_string(&status).unwrap();
    assert_eq!(serde_json::from_str::<ExportStatus>(&json).unwrap(), status);

    let encoder = EncoderInfo {
        id: "libx264".to_owned(),
        codec: "h264".to_owned(),
        kind: EncoderKind::Software,
        available: true,
        reason: None,
        measured_ms: Some(12.5),
    };
    let json = serde_json::to_string(&encoder).unwrap();
    assert_eq!(serde_json::from_str::<EncoderInfo>(&json).unwrap(), encoder);

    let peaks = AudioPeaks::new(
        AssetId::from("a1"),
        100,
        1_000_000,
        vec![AudioPeak {
            min: -0.5,
            max: 0.75,
        }],
    );
    let json = serde_json::to_string(&peaks).unwrap();
    assert_eq!(serde_json::from_str::<AudioPeaks>(&json).unwrap(), peaks);
}

#[test]
fn animation_sampling_and_unclamped_position() {
    let animated = Animated::Keyframed(vec![
        Keyframe::new(0, 0.0_f32, Interpolation::Linear),
        Keyframe::new(1_000_000, 10.0, Interpolation::EaseIn),
        Keyframe::new(
            2_000_000,
            20.0,
            Interpolation::CubicBezier {
                x1: 0.25,
                y1: 0.1,
                x2: 0.25,
                y2: 1.0,
            },
        ),
    ]);
    assert_eq!(animated.sample(-100), 0.0);
    assert!((animated.sample(500_000) - 5.0).abs() < 1e-4);
    let ease_in = animated.sample(1_500_000);
    assert!((ease_in - 12.5).abs() < 1e-4);
    let bezier = animated.sample(2_000_000);
    assert!((bezier - 20.0).abs() < 1e-4);
    assert!(animated.sample(5_000_000) == 20.0);

    let mut clip = Clip::new_media(ClipId::from("c"), AssetId::from("a"), 0, 0, 1_000_000);
    clip.transform.position = Animated::Static(Vec2::new(-3.5, 4.25));
    assert!(clip.transform.validate(clip.duration).is_ok());
    let sampled = clip.transform.sample(0);
    assert_eq!(sampled.position, Vec2::new(-3.5, 4.25));
}
