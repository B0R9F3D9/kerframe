//! Basic integration tests for `kerframe-core`: project validation, JSON round-trips, atomic
//! transactions, undo/redo, split/trim behaviour, effects, shared DTO serialization and
use std::sync::Arc;

use kerframe_core::export::{
    AudioCodec, EncoderCapabilities, EncoderSpeed, ExportContainer, ExportPreset, RateControlKind,
};
use kerframe_core::export::{
    EncoderInfo, EncoderKind, ExportCommand, ExportConfig, ExportPixelFormat, ExportStage,
    ExportStatus, RateControl,
};
use kerframe_core::frames::{AudioPeak, AudioPeaks};
use kerframe_core::{
    Animated, AnimatedProperty, AnimatedValue, Asset, AssetId, AssetKind, AssetMetadata,
    AssetStatus, AudioStreamInfo, CanvasSettings, Clip, ClipId, CoreError, Crop, EditCommand,
    EditSource, Effect, EffectId, EffectKind, Interpolation, Keyframe, LayerParam, MAX_UNDO_STEPS,
    PixelFormat, Project, ProjectEngine, ProjectEvent, PropertyChange, Rational, TextClipData,
    TextStyle, TimeUs, Track, TrackId, TrackKind, Transaction, TrimEdge, Vec2, WordTiming,
    from_json_str, online_asset, to_json_string,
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

#[expect(
    clippy::unwrap_used,
    reason = "test setup helper is only called from #[test] functions"
)]
fn video_and_text_engine() -> ProjectEngine {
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
fn split_video_clip_interpolates_boundary_keyframe() {
    let mut engine = video_and_text_engine();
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
}

#[test]
fn split_and_trim_subtitle_words_are_rebased() {
    let mut engine = video_and_text_engine();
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
    assert_eq!(left_sub.text().unwrap().words.len(), 2);
    assert_eq!(left_sub.text().unwrap().words[1].end_us, 1_000_000);
    assert_eq!(right_sub.text().unwrap().words[0].text, "brave");
    assert_eq!(right_sub.text().unwrap().words[0].start_us, 0);
    assert_eq!(right_sub.text().unwrap().words[0].end_us, 200_000);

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
    assert_eq!(trimmed.text().unwrap().words[0].start_us, 0);
    assert_eq!(trimmed.text().unwrap().words[0].end_us, 200_000);
}

#[test]
fn trim_video_start_and_undo_redo_restore_previous_splits() {
    let mut engine = video_and_text_engine();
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

    for _ in 0..3 {
        engine.undo().unwrap();
    }
    assert!(engine.undo().is_ok());
    assert!(
        engine
            .project()
            .find_clip(&ClipId::from("c1_split_1000000"))
            .is_none()
    );
    assert_eq!(engine.redo_depth(), 4);
}

#[expect(
    clippy::unwrap_used,
    reason = "test setup helper is only called from #[test] functions"
)]
fn effects_engine() -> ProjectEngine {
    let mut engine = ProjectEngine::new(Project::new(canvas())).unwrap();
    engine
        .apply(tx(
            "setup",
            vec![
                EditCommand::AddAsset {
                    asset: video_asset("v1", 2_000_000),
                },
                EditCommand::AddTrack {
                    track: Track::new(TrackId::from("v1"), TrackKind::Video, "V1"),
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
                    effect,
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
                    change: PropertyChange::Opacity {
                        clip_id: ClipId::from("c1"),
                        value: 0.75,
                    },
                },
                EditCommand::SetProperty {
                    change: PropertyChange::LayerParam {
                        clip_id: ClipId::from("c1"),
                        param: LayerParam::CornerRadius,
                        value: 0.2,
                    },
                },
                EditCommand::SetProperty {
                    change: PropertyChange::Crop {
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
    engine
}

#[test]
fn effects_and_properties_apply() {
    let engine = effects_engine();
    let (_, _, clip) = engine.project().find_clip(&ClipId::from("c1")).unwrap();
    assert_eq!(clip.effects.len(), 2);
    assert_eq!(clip.transform.opacity.sample(0), 0.75);
    assert_eq!(clip.crop.left, 0.1);
}

#[test]
fn effects_reorder_remove_and_undo() {
    let mut engine = effects_engine();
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
    assert_eq!(clip.effects[1].id, EffectId::from("blur1"));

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
}

#[test]
fn asset_removal_and_audio_stream_selection_validate() {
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
                    change: PropertyChange::AudioStreamIndex {
                        clip_id: ClipId::from("ac1"),
                        stream_index: 9,
                    },
                }],
            ))
            .is_err()
    );
}

#[test]
fn subtitles_import_and_asset_relink_undo() {
    let mut engine = ProjectEngine::new(Project::new(canvas())).unwrap();
    engine
        .apply(tx(
            "setup",
            vec![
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
                    track: Track::new(TrackId::from("subs"), TrackKind::OverlayText, "Subs"),
                },
            ],
        ))
        .unwrap();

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
        let asset = Arc::make_mut(project.assets.get_mut(&AssetId::from("a1")).unwrap());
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
        rate_control: RateControl::Crf { crf: 18.0 },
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
        capabilities: Default::default(),
    };
    let json = serde_json::to_string(&encoder).unwrap();
    assert_eq!(serde_json::from_str::<EncoderInfo>(&json).unwrap(), encoder);

    let peaks = AudioPeaks {
        asset_id: AssetId::from("a1"),
        step_ms: 100,
        duration_us: 1_000_000,
        peaks: vec![AudioPeak {
            min: -0.5,
            max: 0.75,
        }],
    };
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

#[test]
fn absolute_frame_and_audio_sample_boundaries_are_drift_free() {
    use kerframe_core::{round_i128, us_to_sample};

    assert_eq!(round_i128(1, 2), 0);
    assert_eq!(round_i128(3, 2), 2);
    assert_eq!(round_i128(-1, 2), 0);
    assert_eq!(round_i128(-3, 2), -2);
    assert_eq!(round_i128(5, 2), 2);
    assert_eq!(round_i128(7, 2), 4);
    assert_eq!(round_i128(1, 0), 0);

    // Adjacent clips split at any timestamp share the exact integer sample boundary.
    for rate in [44_100_u32, 48_000, 96_000] {
        for boundary_us in [33_333_i64, 123_456, 1_000_005, 10_000_000] {
            let left_end = us_to_sample(boundary_us, rate);
            let right_start = us_to_sample(boundary_us, rate);
            assert_eq!(left_end, right_start);
            assert_eq!(
                us_to_sample(boundary_us + 1_000_000, rate) - left_end,
                i64::from(rate)
            );
        }
    }

    let ntsc = Rational::new(30_000, 1001);
    assert_eq!(ntsc.frame_to_us_round(30_000), 1_001_000_000);
}

#[test]
fn snapshot_undo_history_shares_cow_arcs_and_updates_recovery() {
    let mut engine = ProjectEngine::new(Project::new(CanvasSettings::default())).unwrap();
    let recovery = engine.recovery_snapshot();
    assert_eq!(recovery.load_full().unwrap().revision(), 0);

    engine
        .apply(Transaction::new(
            "setup",
            EditSource::Human,
            vec![
                EditCommand::AddAsset {
                    asset: online_asset_fixture("v1", 10_000_000),
                },
                EditCommand::AddTrack {
                    track: Track::new(TrackId::from("t1"), TrackKind::Video, "V1"),
                },
                EditCommand::AddTrack {
                    track: Track::new(TrackId::from("t2"), TrackKind::OverlayText, "Subs"),
                },
                EditCommand::AddClip {
                    track_id: TrackId::from("t1"),
                    clip: Box::new(Clip::new_media(
                        ClipId::from("c1"),
                        AssetId::from("v1"),
                        0,
                        0,
                        2_000_000,
                    )),
                },
                EditCommand::AddClip {
                    track_id: TrackId::from("t1"),
                    clip: Box::new(Clip::new_media(
                        ClipId::from("c2"),
                        AssetId::from("v1"),
                        2_000_000,
                        0,
                        2_000_000,
                    )),
                },
                EditCommand::AddClip {
                    track_id: TrackId::from("t2"),
                    clip: Box::new(Clip::new_text(
                        ClipId::from("s1"),
                        TextClipData::plain("sub"),
                        0,
                        1_000_000,
                    )),
                },
            ],
        ))
        .unwrap();

    let before_snapshot = engine.snapshot();
    engine
        .apply(Transaction::new(
            "edit c1",
            EditSource::Human,
            vec![EditCommand::SetProperty {
                change: PropertyChange::ClipEnabled {
                    clip_id: ClipId::from("c1"),
                    enabled: false,
                },
            }],
        ))
        .unwrap();
    let after_snapshot = engine.snapshot();
    // Untouched track t2, untouched sibling clip c2, and untouched asset v1 share Arc pointers.
    assert!(!Arc::ptr_eq(
        &before_snapshot.timeline.tracks[0],
        &after_snapshot.timeline.tracks[0]
    ));
    assert!(Arc::ptr_eq(
        &before_snapshot.timeline.tracks[1],
        &after_snapshot.timeline.tracks[1]
    ));
    assert!(!Arc::ptr_eq(
        &before_snapshot.timeline.tracks[0].clips[0],
        &after_snapshot.timeline.tracks[0].clips[0]
    ));
    assert!(Arc::ptr_eq(
        &before_snapshot.timeline.tracks[0].clips[1],
        &after_snapshot.timeline.tracks[0].clips[1]
    ));
    assert!(Arc::ptr_eq(
        before_snapshot.assets.get(&AssetId::from("v1")).unwrap(),
        after_snapshot.assets.get(&AssetId::from("v1")).unwrap(),
    ));
    assert_eq!(recovery.load_full().unwrap().revision(), engine.revision());
}

#[test]
fn undo_history_is_capped_at_200() {
    assert_eq!(MAX_UNDO_STEPS, 200);
    let mut engine = ProjectEngine::new(Project::new(CanvasSettings::default())).unwrap();
    engine
        .apply(Transaction::new(
            "setup",
            EditSource::Human,
            vec![
                EditCommand::AddAsset {
                    asset: online_asset_fixture("v1", 10_000_000),
                },
                EditCommand::AddTrack {
                    track: Track::new(TrackId::from("t1"), TrackKind::Video, "V1"),
                },
                EditCommand::AddClip {
                    track_id: TrackId::from("t1"),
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
    engine
        .apply(Transaction::new(
            "edit c1",
            EditSource::Human,
            vec![EditCommand::SetProperty {
                change: PropertyChange::ClipEnabled {
                    clip_id: ClipId::from("c1"),
                    enabled: false,
                },
            }],
        ))
        .unwrap();

    // Push past 200 undo steps; depth must stay bounded at 200 while revisions advance cleanly.
    for step in 0..205_u32 {
        let rev_before = engine.revision();
        // Alternate sources so the coalescing contract keeps every edit as its own step.
        let source = if step % 2 == 0 {
            EditSource::Human
        } else {
            EditSource::Agent
        };
        engine
            .apply(Transaction::new(
                format!("step-{step}"),
                source,
                vec![EditCommand::SetProperty {
                    change: PropertyChange::Opacity {
                        clip_id: ClipId::from("c1"),
                        value: (step % 100) as f32 / 100.0,
                    },
                }],
            ))
            .unwrap();
        assert_eq!(engine.revision(), rev_before + 1);
    }
    assert_eq!(engine.undo_depth(), MAX_UNDO_STEPS);
    assert_eq!(engine.undo_label(), Some("step-204"));
    for _ in 0..MAX_UNDO_STEPS {
        engine.undo().unwrap();
    }
    assert!(!engine.can_undo());
    assert!(matches!(engine.undo(), Err(CoreError::NothingToUndo)));
    // Oldest steps (setup, edit c1, step-0..=step-4) were evicted; step-4 remains as oldest base.
    let surviving_c1 = engine.project().find_clip(&ClipId::from("c1")).unwrap().2;
    assert!(!surviving_c1.enabled);
    assert_eq!(surviving_c1.transform.opacity, Animated::Static(0.04));
}

#[test]
fn cow_shares_599_subtitles_when_editing_one_of_600() {
    use std::sync::Arc;

    let mut engine = ProjectEngine::new(Project::new(CanvasSettings::default())).unwrap();
    let subtitles: Vec<EditCommand> = (0..600_u32)
        .map(|i| {
            let start = i64::from(i) * 500_000;
            EditCommand::AddClip {
                track_id: TrackId::from("subs"),
                clip: Box::new(Clip::new_text(
                    ClipId::from(format!("sub_{i:03}")),
                    TextClipData::plain(format!("line {i}")),
                    start,
                    400_000,
                )),
            }
        })
        .collect();
    let mut setup_cmds = vec![EditCommand::AddTrack {
        track: Track::new(TrackId::from("subs"), TrackKind::OverlayText, "Subtitles"),
    }];
    setup_cmds.extend(subtitles);
    engine
        .apply(Transaction::new(
            "add 600 subs",
            EditSource::Human,
            setup_cmds,
        ))
        .unwrap();

    let before = engine.snapshot();
    engine
        .apply(Transaction::new(
            "edit middle subtitle",
            EditSource::Human,
            vec![EditCommand::SetProperty {
                change: PropertyChange::Opacity {
                    clip_id: ClipId::from("sub_300"),
                    value: 0.5,
                },
            }],
        ))
        .unwrap();
    let after = engine.snapshot();
    assert_eq!(before.timeline.tracks[0].clips.len(), 600);
    for idx in 0..600 {
        let same_ptr = Arc::ptr_eq(
            &before.timeline.tracks[0].clips[idx],
            &after.timeline.tracks[0].clips[idx],
        );
        if idx == 300 {
            assert!(!same_ptr, "edited subtitle must clone its Arc<Clip>");
        } else {
            assert!(same_ptr, "untouched subtitle {idx} must share Arc<Clip>");
        }
    }
}

#[test]
fn color_grade_defaults_match_animated_fixture() {
    let non_lut_grade = Effect::new(EffectId::from("g1"), EffectKind::color_grade());
    if let EffectKind::ColorGrade {
        exposure,
        contrast,
        saturation,
        temperature,
        tint,
        lift,
        gamma,
        gain,
        lut_asset_id,
    } = &non_lut_grade.kind
    {
        assert_eq!(*exposure, Animated::Static(0.0));
        assert_eq!(*contrast, Animated::Static(1.0));
        assert_eq!(*saturation, Animated::Static(1.0));
        assert_eq!(*temperature, Animated::Static(0.0));
        assert_eq!(*tint, Animated::Static(0.0));
        assert_eq!(*lift, Animated::Static([0.0; 3]));
        assert_eq!(*gamma, Animated::Static([1.0; 3]));
        assert_eq!(*gain, Animated::Static([1.0; 3]));
        assert_eq!(*lut_asset_id, None);
    } else {
        panic!("expected color grade");
    }
}

#[expect(
    clippy::unwrap_used,
    reason = "test setup helper is only called from #[test] functions"
)]
fn lut_engine() -> ProjectEngine {
    let mut engine = ProjectEngine::new(Project::new(CanvasSettings::default())).unwrap();
    let lut = Asset::new(
        AssetId::from("lut1"),
        AssetKind::Lut,
        "look.cube",
        "/luts/look.cube",
        AssetMetadata::default(),
    );
    let grade = Effect::new(EffectId::from("g1"), EffectKind::color_grade());
    engine
        .apply(Transaction::new(
            "add clip and lut",
            EditSource::Human,
            vec![
                EditCommand::AddAsset {
                    asset: online_asset_fixture("v1", 5_000_000),
                },
                EditCommand::AddAsset { asset: lut },
                EditCommand::AddTrack {
                    track: Track::new(TrackId::from("t1"), TrackKind::Video, "V1"),
                },
                EditCommand::AddClip {
                    track_id: TrackId::from("t1"),
                    clip: Box::new(Clip::new_media(
                        ClipId::from("c1"),
                        AssetId::from("v1"),
                        0,
                        0,
                        2_000_000,
                    )),
                },
                EditCommand::AddEffect {
                    clip_id: ClipId::from("c1"),
                    effect: grade,
                    index: None,
                },
                EditCommand::SetProperty {
                    change: PropertyChange::EffectLutAssetId {
                        clip_id: ClipId::from("c1"),
                        effect_id: EffectId::from("g1"),
                        asset_id: Some(AssetId::from("lut1")),
                    },
                },
            ],
        ))
        .unwrap();
    engine
}

#[test]
fn lut_asset_reference_blocks_removal_and_relinks() {
    let mut engine = lut_engine();

    // RemoveAsset must fail while referenced by ColorGrade.lut_asset_id.
    assert!(matches!(
        engine.apply(Transaction::new(
            "remove lut",
            EditSource::Human,
            vec![EditCommand::RemoveAsset {
                asset_id: AssetId::from("lut1"),
            }],
        )),
        Err(CoreError::Validation(_))
    ));

    // RelinkAsset works cleanly for AssetKind::Lut without media streams/dimensions.
    engine
        .apply(Transaction::new(
            "relink lut",
            EditSource::Human,
            vec![EditCommand::RelinkAsset {
                asset_id: AssetId::from("lut1"),
                relative_path: "luts/teal.cube".to_owned(),
                fallback_absolute_path: "/luts/teal.cube".to_owned(),
                metadata: AssetMetadata::default(),
            }],
        ))
        .unwrap();
    assert_eq!(
        engine
            .project()
            .find_asset(&AssetId::from("lut1"))
            .unwrap()
            .relative_path,
        "luts/teal.cube"
    );
}

#[test]
fn clearing_lut_reference_allows_remove_and_undo() {
    let mut engine = lut_engine();

    // Clearing lut_asset_id and removing the asset succeeds in one transaction and cleanly undoes.
    engine
        .apply(Transaction::new(
            "clear and remove lut",
            EditSource::Human,
            vec![
                EditCommand::SetProperty {
                    change: PropertyChange::EffectLutAssetId {
                        clip_id: ClipId::from("c1"),
                        effect_id: EffectId::from("g1"),
                        asset_id: None,
                    },
                },
                EditCommand::RemoveAsset {
                    asset_id: AssetId::from("lut1"),
                },
            ],
        ))
        .unwrap();
    assert!(
        engine
            .project()
            .find_asset(&AssetId::from("lut1"))
            .is_none()
    );
    engine.undo().unwrap();
    assert!(
        engine
            .project()
            .find_asset(&AssetId::from("lut1"))
            .is_some()
    );
}

#[test]
fn export_preset_defaults_and_youtube_master_presets() {
    let mp4 = ExportConfig {
        output_path: "video.mp4".to_owned(),
        ..ExportConfig::default()
    };
    assert_eq!(mp4.resolved_audio_codec(), AudioCodec::Aac);
    assert_eq!(mp4.target_lufs, Some(-14.0));
    assert!(!mp4.use_render_cache);
    assert_eq!(mp4.encoder_speed, EncoderSpeed::Fast);

    let webm = ExportConfig {
        output_path: "clip.WebM".to_owned(),
        container: ExportContainer::Webm,
        ..ExportConfig::default()
    };
    assert_eq!(webm.resolved_audio_codec(), AudioCodec::Opus);
    let mp4_opus = ExportConfig {
        output_path: "clip.mp4".to_owned(),
        container: ExportContainer::Mkv,
        ..ExportConfig::default()
    };
    assert_eq!(mp4_opus.resolved_audio_codec(), AudioCodec::Opus);

    let yt1080 = ExportPreset::YouTube1080p60
        .build_config("yt1080.mp4", 60_000_000, true)
        .unwrap();
    assert_eq!(yt1080.export_preset, Some(ExportPreset::YouTube1080p60));
    assert_eq!(yt1080.preset.as_deref(), Some("medium"));
    assert_eq!(yt1080.output_width, Some(1920));
    assert_eq!(yt1080.output_height, Some(1080));
    assert_eq!(yt1080.output_fps, Some(Rational::new(60, 1)));
    assert!(!yt1080.pixel_format.is_10bit());
    yt1080.validate().unwrap();

    let yt4k = ExportPreset::YouTube4k60
        .build_config("yt4k.mp4", 60_000_000, true)
        .unwrap();
    assert_eq!(yt4k.export_preset, Some(ExportPreset::YouTube4k60));
    assert_eq!(yt4k.preset.as_deref(), Some("medium"));
    assert_eq!(yt4k.output_width, Some(3840));
    assert_eq!(yt4k.output_height, Some(2160));
    assert_eq!(yt4k.output_fps, Some(Rational::new(60, 1)));
    assert!(!yt4k.pixel_format.is_10bit());
    yt4k.validate().unwrap();

    let master = ExportPreset::Master10Bit
        .build_config("master.mp4", 60_000_000, true)
        .unwrap();
    assert_eq!(master.export_preset, Some(ExportPreset::Master10Bit));
    assert!(master.pixel_format.is_10bit());
    assert_eq!(master.encoder_speed, EncoderSpeed::Quality);
    master.validate().unwrap();
}

#[test]
fn discord_preset_mute_and_bitrate_calculation() {
    let discord = ExportPreset::Discord10Mb
        .build_config("discord.mp4", 60_000_000, true)
        .unwrap();
    assert_eq!(discord.export_preset, Some(ExportPreset::Discord10Mb));
    assert_eq!(discord.preset.as_deref(), Some("medium"));
    assert!(matches!(discord.rate_control, RateControl::Vbr { .. }));
    assert_eq!(discord.audio_bitrate_kbps, Some(96));
    let discord_roundtrip: ExportConfig =
        serde_json::from_str(&serde_json::to_string(&discord).unwrap()).unwrap();
    assert_eq!(discord_roundtrip, discord);

    let discord_mute = ExportPreset::Discord10Mb
        .build_config("discord_mute.mp4", 60_000_000, false)
        .unwrap();
    assert_eq!(discord_mute.audio_bitrate_kbps, None);
    let RateControl::Vbr {
        target_kbps: mute_kbps,
        ..
    } = discord_mute.rate_control
    else {
        panic!("expected vbr");
    };
    let RateControl::Vbr {
        target_kbps: audio_kbps,
        ..
    } = discord.rate_control
    else {
        panic!("expected vbr");
    };
    assert!(mute_kbps > audio_kbps);

    assert!(ExportPreset::calculate_bitrate_kbps(0, 60_000_000, 96).is_err());
    assert!(ExportPreset::calculate_bitrate_kbps(1_000_000, 0, 96).is_err());
    assert!(ExportPreset::calculate_bitrate_kbps(1_000_000, -100, 96).is_err());
    assert!(ExportPreset::calculate_bitrate_kbps(10 * 1024 * 1024, 3_600_000_000, 96).is_err());
    assert!(ExportPreset::calculate_bitrate_kbps(10 * 1024 * 1024, 1_000, 96).is_ok());
}

#[test]
fn export_config_rejects_invalid_rate_audio_loudness_options_and_range() {
    let mut invalid = ExportConfig {
        rate_control: RateControl::Crf { crf: f32::NAN },
        ..ExportConfig::default()
    };
    assert!(invalid.validate().is_err());
    invalid.rate_control = RateControl::Crf { crf: -1.0 };
    assert!(invalid.validate().is_err());

    invalid = ExportConfig {
        target_lufs: Some(-70.1),
        ..ExportConfig::default()
    };
    assert!(invalid.validate().is_err());
    invalid.target_lufs = Some(0.1);
    assert!(invalid.validate().is_err());
    invalid.target_lufs = Some(f32::NAN);
    assert!(invalid.validate().is_err());

    invalid = ExportConfig {
        rate_control: RateControl::Vbr {
            target_kbps: 0,
            max_kbps: None,
        },
        ..ExportConfig::default()
    };
    assert!(invalid.validate().is_err());
    invalid.rate_control = RateControl::Vbr {
        target_kbps: 5_000,
        max_kbps: Some(4_000),
    };
    assert!(invalid.validate().is_err());

    invalid = ExportConfig::default();
    invalid
        .encoder_options
        .insert("   ".to_owned(), "1".to_owned());
    assert!(invalid.validate().is_err());

    invalid = ExportConfig {
        range: Some((-1, 100)),
        ..ExportConfig::default()
    };
    assert!(invalid.validate().is_err());
    invalid.range = Some((100, 100));
    assert!(invalid.validate().is_err());
    invalid.range = Some((200, 100));
    assert!(invalid.validate().is_err());
}

#[test]
fn encoder_capabilities_reject_crf_and_oversized_output() {
    let mp4 = ExportConfig {
        output_path: "video.mp4".to_owned(),
        ..ExportConfig::default()
    };
    let openh264 = EncoderInfo {
        id: "libopenh264".to_owned(),
        codec: "h264".to_owned(),
        kind: EncoderKind::Software,
        available: true,
        reason: None,
        measured_ms: Some(15.0),
        capabilities: EncoderCapabilities {
            supported_pixel_formats: vec![ExportPixelFormat::Yuv420p],
            supported_rate_controls: vec![
                RateControlKind::Cbr,
                RateControlKind::Vbr,
                RateControlKind::Cqp,
            ],
            max_width: 4096,
            max_height: 2304,
            ..EncoderCapabilities::default()
        },
    };
    // Default ExportConfig uses Crf -> rejected against libopenh264 capabilities.
    assert!(mp4.validate_against_encoder(&openh264, 1920, 1080).is_err());

    let valid_vbr = ExportConfig {
        output_path: "discord.mp4".to_owned(),
        rate_control: RateControl::Vbr {
            target_kbps: 2_000,
            max_kbps: None,
        },
        ..ExportConfig::default()
    };
    assert!(
        valid_vbr
            .validate_against_encoder(&openh264, 1920, 1080)
            .is_ok()
    );
    assert!(
        valid_vbr
            .validate_against_encoder(&openh264, 7680, 4320)
            .is_err()
    );
}

fn online_asset_fixture(id: &str, duration_us: TimeUs) -> Asset {
    Asset::new(
        AssetId::from(id),
        AssetKind::Video,
        format!("{id}.mp4"),
        format!("/media/{id}.mp4"),
        AssetMetadata {
            duration_us,
            width: 1920,
            height: 1080,
            fps: Some(Rational::new(30, 1)),
            ..AssetMetadata::default()
        },
    )
}
