//! Persistence, JSON schema/validation and coordinate-contract tests for `kerframe-core`.
//!
//! Covers `.kerframe.json` schema/version errors, unknown fields, runtime `Asset.status`
//! handling, path-resolution priority, atomic saves without temp leftovers, project/model
//! invariants (canvas, assets, clip exclusivity, text/audio track rules, sorted non-overlapping
//! clips), and preservation of normalized coordinates across canvas aspect and proxy changes.

#[path = "../../kerframe-core/tests/deep_cases/support.rs"]
mod support;

use std::fs;
use std::path::PathBuf;
use support::*;

use kerframe_core::{from_json_str, to_json_string};
use kerframe_session::{load_project_file, resolve_asset_path, save_project_atomic};

#[test]
fn json_schema_version_missing_wrong_and_broken_documents_rejected() {
    let project = Project::new(canvas());
    let json = to_json_string(&project).unwrap();
    assert!(json.ends_with('\n'));
    let value: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(value["schema_version"], 1);
    for key in ["metadata", "canvas", "assets", "timeline"] {
        assert!(value.get(key).is_some(), "missing root field {key}");
    }
    let parsed = from_json_str(&json).unwrap();
    assert_eq!(parsed, project);

    let mut missing = value.clone();
    missing.as_object_mut().unwrap().remove("schema_version");
    let missing_json = serde_json::to_string(&missing).unwrap();
    assert!(matches!(
        from_json_str(&missing_json),
        Err(CoreError::Json(_))
    ));

    for wrong in [0_u64, 2, 99] {
        let mut candidate = value.clone();
        candidate["schema_version"] = serde_json::json!(wrong);
        let error = from_json_str(&serde_json::to_string(&candidate).unwrap()).unwrap_err();
        match error {
            CoreError::InvalidSchemaVersion { found, expected } => {
                assert_eq!(u64::from(found), wrong);
                assert_eq!(expected, 1);
            }
            other => panic!("unexpected error: {other:?}"),
        }
    }
    for broken in [
        "",
        "{",
        "not json",
        "null",
        "[]",
        "{}",
        r#"{"schema_version":1}"#,
        r#"{"schema_version":"1","metadata":{},"canvas":{},"assets":{},"timeline":{}}"#,
    ] {
        assert!(
            matches!(from_json_str(broken), Err(CoreError::Json(_))),
            "document should fail as JSON error: {broken}"
        );
    }

    let mut odd = value.clone();
    odd["canvas"]["width"] = serde_json::json!(641);
    assert!(matches!(
        from_json_str(&serde_json::to_string(&odd).unwrap()),
        Err(CoreError::Validation(_))
    ));
    let mut zero = value;
    zero["canvas"]["height"] = serde_json::json!(0);
    assert!(matches!(
        from_json_str(&serde_json::to_string(&zero).unwrap()),
        Err(CoreError::Validation(_))
    ));
    let mut invalid = project.clone();
    invalid.canvas.width = 641;
    assert!(matches!(
        to_json_string(&invalid),
        Err(CoreError::Validation(_))
    ));
    let mut wrong_version = project;
    wrong_version.schema_version = 2;
    assert!(matches!(
        to_json_string(&wrong_version),
        Err(CoreError::InvalidSchemaVersion {
            found: 2,
            expected: 1
        })
    ));
}

#[test]
fn unknown_fields_ignored_and_asset_status_not_serialized() {
    let mut engine = engine_with(vec![
        EditCommand::AddAsset {
            asset: video_asset("v1", 5_000_000),
        },
        EditCommand::AddTrack {
            track: track("t1", TrackKind::Video),
        },
        add_clip("t1", media_clip("c1", "v1", 0, 0, 2_000_000)),
    ]);
    apply(
        &mut engine,
        "extra content",
        vec![
            set_prop(PropertyChange::ProjectMetadata {
                value: ProjectMetadata {
                    name: "Named".to_owned(),
                    author: Some("Auth".to_owned()),
                    description: None,
                },
            }),
            EditCommand::AddEffect {
                clip_id: ClipId::from("c1"),
                effect: blur_effect("fx1"),
                index: None,
            },
            add_vec2_kf(
                "c1",
                AnimatedProperty::TransformPosition,
                0,
                Vec2::new(1.0, -2.0),
            ),
        ],
    );
    let project = engine.project().clone();
    assert_eq!(
        project.assets.get(&AssetId::from("v1")).unwrap().status,
        AssetStatus::Online
    );
    let json = to_json_string(&project).unwrap();
    assert!(!json.contains("\"status\""));
    assert!(json.contains("\"schema_version\": 1"));

    let mut value: serde_json::Value = serde_json::from_str(&json).unwrap();
    value["future_root"] = serde_json::json!({"a": [1, 2, 3]});
    value["future_null"] = serde_json::Value::Null;
    value["metadata"]["future_meta"] = serde_json::json!("x");
    value["canvas"]["future_canvas"] = serde_json::json!(true);
    value["assets"]["v1"]["future_asset"] = serde_json::json!(123);
    value["assets"]["v1"]["status"] = serde_json::json!("online");
    value["assets"]["v1"]["metadata"]["future_probe"] = serde_json::json!([1]);
    value["timeline"]["future_timeline"] = serde_json::json!("y");
    value["timeline"]["tracks"][0]["future_track"] = serde_json::json!(0);
    value["timeline"]["tracks"][0]["clips"][0]["future_clip"] = serde_json::json!("z");
    value["timeline"]["tracks"][0]["clips"][0]["effects"][0]["future_effect"] =
        serde_json::json!({});
    value["timeline"]["tracks"][0]["clips"][0]["transform"]["position"]["value"][0]["future_kf"] =
        serde_json::json!(false);

    let parsed = from_json_str(&serde_json::to_string(&value).unwrap()).unwrap();
    let mut expected = project;
    for asset in expected.assets.values_mut() {
        Arc::make_mut(asset).status = AssetStatus::MissingMedia;
    }
    assert_eq!(parsed, expected);
    assert_eq!(
        parsed.assets.get(&AssetId::from("v1")).unwrap().status,
        AssetStatus::MissingMedia
    );
    assert_eq!(to_json_string(&parsed).unwrap(), json);
}

fn persistence_fixture() -> (TempDir, PathBuf, Project) {
    let dir = TempDir::new("deep-persistence");
    let project_dir = dir.join("nested").join("projects");
    assert!(fs::create_dir_all(&project_dir).is_ok());
    let relative_file = project_dir.join("rel.mp4");
    let fallback_file = dir.join("fallback.mp4");
    let missing_fallback = dir.join("missing.mp4");
    assert!(fs::write(&relative_file, b"relative").is_ok());
    assert!(fs::write(&fallback_file, b"fallback").is_ok());

    let mut project = Project::new(canvas());
    let mut rel_asset = Asset::new(
        AssetId::from("rel"),
        AssetKind::Video,
        "rel.mp4",
        fallback_file.to_string_lossy().into_owned(),
        video_metadata(5_000_000),
    );
    rel_asset.status = AssetStatus::Online;
    let mut fallback_asset = Asset::new(
        AssetId::from("fallback"),
        AssetKind::Video,
        "missing_rel.mp4",
        fallback_file.to_string_lossy().into_owned(),
        video_metadata(4_000_000),
    );
    fallback_asset.status = AssetStatus::Online;
    let mut missing_asset = Asset::new(
        AssetId::from("missing"),
        AssetKind::Video,
        "missing_rel.mp4",
        missing_fallback.to_string_lossy().into_owned(),
        video_metadata(3_000_000),
    );
    missing_asset.status = AssetStatus::Online;
    project.insert_asset(rel_asset);
    project.insert_asset(fallback_asset);
    project.insert_asset(missing_asset);
    project.metadata = ProjectMetadata {
        name: "Persist".to_owned(),
        author: Some("Author".to_owned()),
        description: Some("Desc".to_owned()),
    };
    let mut video_track = track("t1", TrackKind::Video);
    video_track
        .clips
        .push(Arc::new(media_clip("c1", "missing", 0, 0, 1_000_000)));
    project.push_track(video_track);

    (dir, project_dir, project)
}

#[test]
fn persistence_load_priority_status_and_roundtrip() {
    let (dir, project_dir, project) = persistence_fixture();
    let relative_file = project_dir.join("rel.mp4");
    let fallback_file = dir.join("fallback.mp4");
    let project_path = project_dir.join("my.kerframe.json");

    save_project_atomic(&project, &project_path).unwrap();
    let entries: BTreeSet<String> = fs::read_dir(&project_dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        entries,
        BTreeSet::from(["my.kerframe.json".to_owned(), "rel.mp4".to_owned()])
    );

    let loaded = load_project_file(&project_path).unwrap();
    assert_eq!(
        loaded.assets.get(&AssetId::from("rel")).unwrap().status,
        AssetStatus::Online
    );
    assert_eq!(
        loaded
            .assets
            .get(&AssetId::from("fallback"))
            .unwrap()
            .status,
        AssetStatus::Online
    );
    assert_eq!(
        loaded.assets.get(&AssetId::from("missing")).unwrap().status,
        AssetStatus::MissingMedia
    );
    assert!(loaded.find_clip(&ClipId::from("c1")).is_some());
    assert_eq!(loaded.metadata, project.metadata);
    assert_eq!(loaded.canvas, project.canvas);
    assert_eq!(loaded.timeline, project.timeline);
    assert_eq!(
        resolve_asset_path(
            &project_dir,
            loaded.assets.get(&AssetId::from("rel")).unwrap()
        ),
        Some(relative_file)
    );
    assert_eq!(
        resolve_asset_path(
            &project_dir,
            loaded.assets.get(&AssetId::from("fallback")).unwrap()
        ),
        Some(fallback_file)
    );
    assert_eq!(
        resolve_asset_path(
            &project_dir,
            loaded.assets.get(&AssetId::from("missing")).unwrap()
        ),
        None
    );

    let json = fs::read_to_string(&project_path).unwrap();
    let parsed = from_json_str(&json).unwrap();
    let mut expected_roundtrip = loaded;
    for asset in expected_roundtrip.assets.values_mut() {
        Arc::make_mut(asset).status = AssetStatus::MissingMedia;
    }
    assert_eq!(parsed, expected_roundtrip);
    assert_eq!(to_json_string(&parsed).unwrap(), json);
}

#[test]
fn persistence_resolution_tracks_deleted_files_and_atomic_overwrite() {
    let (dir, project_dir, mut updated) = persistence_fixture();
    let relative_file = project_dir.join("rel.mp4");
    let fallback_file = dir.join("fallback.mp4");
    let project_path = project_dir.join("my.kerframe.json");
    save_project_atomic(&updated, &project_path).unwrap();

    fs::remove_file(&relative_file).unwrap();
    let loaded = load_project_file(&project_path).unwrap();
    assert_eq!(
        loaded.assets.get(&AssetId::from("rel")).unwrap().status,
        AssetStatus::Online
    );
    assert_eq!(
        resolve_asset_path(
            &project_dir,
            loaded.assets.get(&AssetId::from("rel")).unwrap()
        ),
        Some(fallback_file)
    );
    fs::remove_file(dir.join("fallback.mp4")).unwrap();
    let loaded = load_project_file(&project_path).unwrap();
    assert_eq!(
        loaded.assets.get(&AssetId::from("rel")).unwrap().status,
        AssetStatus::MissingMedia
    );
    assert_eq!(
        loaded
            .assets
            .get(&AssetId::from("fallback"))
            .unwrap()
            .status,
        AssetStatus::MissingMedia
    );

    updated.metadata.name = "Updated".to_owned();
    save_project_atomic(&updated, &project_path).unwrap();
    let entries: BTreeSet<String> = fs::read_dir(&project_dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(entries, BTreeSet::from(["my.kerframe.json".to_owned()]));
    let loaded = load_project_file(&project_path).unwrap();
    assert_eq!(loaded.metadata.name, "Updated");
}

#[test]
fn persistence_rejects_invalid_projects_and_broken_files() {
    let (dir, project_dir, mut updated) = persistence_fixture();
    let project_path = project_dir.join("my.kerframe.json");
    updated.metadata.name = "Updated".to_owned();
    save_project_atomic(&updated, &project_path).unwrap();

    let before_bad_save = fs::read_to_string(&project_path).unwrap();
    let mut invalid = updated.clone();
    invalid.canvas.width = 641;
    assert!(matches!(
        save_project_atomic(&invalid, &project_path),
        Err(CoreError::Validation(_))
    ));
    assert_eq!(fs::read_to_string(&project_path).unwrap(), before_bad_save);
    let bad_dir = dir.join("never_created");
    let bad_path = bad_dir.join("bad.kerframe.json");
    assert!(matches!(
        save_project_atomic(&invalid, &bad_path),
        Err(CoreError::Validation(_))
    ));
    assert!(!bad_dir.exists());

    assert!(matches!(
        load_project_file(&dir.join("absent.kerframe.json")),
        Err(CoreError::Io(_))
    ));
    fs::write(dir.join("broken.kerframe.json"), "{ broken").unwrap();
    assert!(matches!(
        load_project_file(&dir.join("broken.kerframe.json")),
        Err(CoreError::Json(_))
    ));

    let nested_path = dir.join("created").join("deep").join("p.kerframe.json");
    save_project_atomic(&updated, &nested_path).unwrap();
    assert!(nested_path.is_file());
}

#[test]
fn canvas_validation_matrix() {
    assert!(canvas().validate().is_ok());
    for invalid in [
        CanvasSettings {
            width: 0,
            ..canvas()
        },
        CanvasSettings {
            height: 0,
            ..canvas()
        },
        CanvasSettings {
            width: 641,
            ..canvas()
        },
        CanvasSettings {
            height: 361,
            ..canvas()
        },
        CanvasSettings {
            fps: Rational::new(0, 1),
            ..canvas()
        },
        CanvasSettings {
            fps: Rational::new(30, 0),
            ..canvas()
        },
        CanvasSettings {
            fps: Rational::new(-30, 1),
            ..canvas()
        },
        CanvasSettings {
            sample_rate: 0,
            ..canvas()
        },
    ] {
        assert!(matches!(invalid.validate(), Err(CoreError::Validation(_))));
    }
    assert!(
        CanvasSettings {
            width: 2,
            height: 2,
            ..canvas()
        }
        .validate()
        .is_ok()
    );
}

fn assert_invalid_assets_rejected(engine: &mut ProjectEngine, assets: Vec<Asset>) {
    let revision = engine.revision();
    for asset in assets {
        let error = apply_err(engine, vec![EditCommand::AddAsset { asset }]);
        assert!(matches!(error, CoreError::Validation(_)));
        assert!(engine.project().assets.is_empty());
        assert_eq!(engine.revision(), revision);
    }
}

#[test]
fn asset_validation_rejects_invalid_identity_and_dimensions() {
    let mut engine = engine_with(vec![]);
    let invalid_assets = vec![
        Asset::new(
            AssetId::from(""),
            AssetKind::Video,
            "a.mp4",
            "/a.mp4",
            video_metadata(1_000_000),
        ),
        Asset::new(
            AssetId::from("nopath"),
            AssetKind::Video,
            "",
            "",
            video_metadata(1_000_000),
        ),
        Asset::new(
            AssetId::from("zero_w"),
            AssetKind::Video,
            "a.mp4",
            "",
            AssetMetadata {
                width: 0,
                ..video_metadata(1_000_000)
            },
        ),
        Asset::new(
            AssetId::from("zero_h"),
            AssetKind::Image,
            "a.png",
            "",
            AssetMetadata {
                width: 10,
                height: 0,
                ..AssetMetadata::default()
            },
        ),
        Asset::new(
            AssetId::from("v_zero_dur"),
            AssetKind::Video,
            "a.mp4",
            "",
            video_metadata(0),
        ),
        Asset::new(
            AssetId::from("a_zero_dur"),
            AssetKind::Audio,
            "a.wav",
            "",
            AssetMetadata {
                duration_us: 0,
                audio_streams: vec![audio_stream(1)],
                ..AssetMetadata::default()
            },
        ),
        Asset::new(
            AssetId::from("seq_zero_dur"),
            AssetKind::ImageSequence,
            "s/%04d.png",
            "",
            AssetMetadata {
                duration_us: 0,
                width: 320,
                height: 180,
                ..AssetMetadata::default()
            },
        ),
    ];

    assert_invalid_assets_rejected(&mut engine, invalid_assets);
}

#[test]
fn asset_validation_rejects_invalid_fps_streams_and_negative_duration() {
    let mut engine = engine_with(vec![]);
    let invalid_assets = vec![
        Asset::new(
            AssetId::from("bad_fps"),
            AssetKind::Video,
            "a.mp4",
            "",
            AssetMetadata {
                fps: Some(Rational::new(30, 0)),
                ..video_metadata(1_000_000)
            },
        ),
        Asset::new(
            AssetId::from("dup_stream"),
            AssetKind::Audio,
            "a.wav",
            "",
            AssetMetadata {
                duration_us: 1_000_000,
                audio_streams: vec![audio_stream(1), audio_stream(1)],
                ..AssetMetadata::default()
            },
        ),
        Asset::new(
            AssetId::from("bad_stream"),
            AssetKind::Audio,
            "a.wav",
            "",
            AssetMetadata {
                duration_us: 1_000_000,
                audio_streams: vec![AudioStreamInfo {
                    stream_index: 1,
                    codec: "aac".to_owned(),
                    sample_rate: 0,
                    channels: 2,
                    language: None,
                }],
                ..AssetMetadata::default()
            },
        ),
        Asset::new(
            AssetId::from("neg_image_dur"),
            AssetKind::Image,
            "a.png",
            "",
            AssetMetadata {
                duration_us: -1,
                width: 10,
                height: 10,
                ..AssetMetadata::default()
            },
        ),
    ];

    assert_invalid_assets_rejected(&mut engine, invalid_assets);
}

#[test]
fn static_image_and_sequence_asset_clip_validation() {
    let mut engine = engine_with(vec![]);
    let image = image_asset("img");
    assert_eq!(image.metadata.duration_us, 0);
    let seq = image_sequence_asset("seq", 5_000_000);
    apply(
        &mut engine,
        "add valid assets",
        vec![
            EditCommand::AddAsset { asset: image },
            EditCommand::AddAsset { asset: seq },
            EditCommand::AddTrack {
                track: track("v1", TrackKind::Video),
            },
        ],
    );
    let error = apply_err(
        &mut engine,
        vec![add_clip(
            "v1",
            media_clip("img_bad", "img", 0, 1, 1_000_000),
        )],
    );
    assert!(matches!(error, CoreError::Validation(_)));
    apply(
        &mut engine,
        "image clip",
        vec![add_clip("v1", media_clip("img_ok", "img", 0, 0, 1_000_000))],
    );
    let mut seq_clip = media_clip("seq_ok", "seq", 2_000_000, 1_000_000, 2_000_000);
    apply(
        &mut engine,
        "sequence clip with source_in",
        vec![add_clip("v1", seq_clip.clone())],
    );
    seq_clip.id = ClipId::from("seq_too_long");
    seq_clip.source_in = 4_000_000;
    let error = apply_err(&mut engine, vec![add_clip("v1", seq_clip)]);
    assert!(matches!(error, CoreError::Validation(_)));
    apply(
        &mut engine,
        "long image",
        vec![add_clip(
            "v1",
            media_clip("img_long", "img", 5_000_000, 0, 30_000_000),
        )],
    );
    assert_eq!(clip_ref(&engine, "img_long").duration, 30_000_000);
}

fn exclusivity_engine() -> ProjectEngine {
    engine_with(vec![
        EditCommand::AddAsset {
            asset: multi_stream_video_asset("mv", 5_000_000, &[1, 2]),
        },
        EditCommand::AddAsset {
            asset: audio_asset("a1", 4_000_000, 1),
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
    ])
}

fn stream_clip(id: &str, asset_id: &str, stream_index: u32) -> Clip {
    let mut clip = media_clip(id, asset_id, 5_000_000, 0, 1_000_000);
    clip.audio.stream_index = stream_index;

    clip
}

#[test]
fn clip_content_exclusivity_and_stream_validation() {
    let mut engine = exclusivity_engine();
    let base = engine.project().clone();
    let mut neither = plain_text_clip("neither", "neither", 0, 1_000_000);
    neither.content = ClipContent::Adjustment;
    let mut both = plain_text_clip("both", "hi", 0, 1_000_000);
    both.content = ClipContent::Compound {
        compound_id: CompoundId::from("missing"),
    };
    let audio_stream1 = stream_clip("a_stream1", "a1", 1);

    let error = apply_err(&mut engine, vec![add_clip("a1", neither)]);
    assert!(matches!(error, CoreError::Validation(_)));
    let error = apply_err(&mut engine, vec![add_clip("txt", both)]);
    assert!(matches!(error, CoreError::Validation(_)));
    let text = plain_text_clip("text_ok", "hi", 0, 1_000_000);
    let error = apply_err(&mut engine, vec![add_clip("v1", text.clone())]);
    assert!(matches!(error, CoreError::Validation(_)));
    let error = apply_err(&mut engine, vec![add_clip("a1", text.clone())]);
    assert!(matches!(error, CoreError::Validation(_)));
    let mut bad_text_source = text;
    bad_text_source.source_in = 1;
    let error = apply_err(&mut engine, vec![add_clip("txt", bad_text_source)]);
    assert!(matches!(error, CoreError::Validation(_)));
    let error = apply_err(
        &mut engine,
        vec![add_clip("a1", stream_clip("mv_stream0", "mv", 0))],
    );
    assert!(matches!(error, CoreError::Validation(_)));
    let error = apply_err(
        &mut engine,
        vec![add_clip("a1", stream_clip("mv_stream3", "mv", 3))],
    );
    assert!(matches!(error, CoreError::Validation(_)));
    let error = apply_err(&mut engine, vec![add_clip("txt", audio_stream1.clone())]);
    assert!(matches!(error, CoreError::Validation(_)));
    let error = apply_err(&mut engine, vec![add_clip("v1", audio_stream1)]);
    assert!(matches!(error, CoreError::Validation(_)));
    assert_eq!(engine.project(), &base);
    assert_eq!(engine.revision(), 1);

    let error = apply_err(
        &mut engine,
        vec![add_clip(
            "txt",
            media_clip("v_on_txt", "mv", 2_000_000, 0, 1_000_000),
        )],
    );
    assert!(matches!(error, CoreError::Validation(_)));
}

#[test]
fn clip_audio_streams_insert_and_effect_duplicate_validation() {
    let mut engine = exclusivity_engine();
    let mut multi_audio_clip = media_clip("mv_stream1", "mv", 0, 0, 2_000_000);
    multi_audio_clip.audio.stream_index = 1;
    let mut multi_audio_clip2 = media_clip("mv_stream2", "mv", 3_000_000, 0, 1_000_000);
    multi_audio_clip2.audio.stream_index = 2;
    let audio_stream1 = stream_clip("a_stream1", "a1", 1);

    apply(
        &mut engine,
        "valid clips",
        vec![
            add_clip("txt", plain_text_clip("text_ok", "hi", 0, 1_000_000)),
            add_clip("a1", multi_audio_clip),
            add_clip("a1", multi_audio_clip2),
            add_clip("a1", audio_stream1),
        ],
    );
    assert_eq!(
        engine
            .project()
            .find_track(&TrackId::from("a1"))
            .unwrap()
            .1
            .clips
            .len(),
        3
    );
    let error = apply_err(
        &mut engine,
        vec![add_clip("a1", media_clip("text_ok", "mv", 0, 0, 1_000_000))],
    );
    assert!(matches!(error, CoreError::DuplicateId { kind: "clip", .. }));

    let mut clip_dup_fx = media_clip("dup_fx", "mv", 3_000_000, 0, 1_000_000);
    clip_dup_fx.effects.push(blur_effect("fxdup"));
    apply(
        &mut engine,
        "clip with effect",
        vec![add_clip("v1", clip_dup_fx)],
    );
    let mut clip_dup_fx2 = media_clip("dup_fx2", "mv", 3_000_000, 0, 1_000_000);
    clip_dup_fx2.effects.push(blur_effect("fxdup"));
    let error = apply_err(&mut engine, vec![add_clip("v1", clip_dup_fx2)]);
    assert!(matches!(
        error,
        CoreError::DuplicateId { kind: "effect", .. }
    ));
    let mut self_dup = media_clip("self_dup", "mv", 4_000_000, 0, 500_000);
    self_dup.effects.push(blur_effect("same"));
    self_dup.effects.push(blur_effect("same"));
    let error = apply_err(&mut engine, vec![add_clip("v1", self_dup)]);
    assert!(matches!(
        error,
        CoreError::DuplicateId { kind: "effect", .. }
    ));
}

#[test]
fn project_validate_enforces_clip_order_overlap_and_key_uniqueness() {
    let engine = exclusivity_engine();
    let mut project = engine.project().clone();
    let track_index = project
        .timeline
        .tracks
        .iter()
        .position(|track| track.id == TrackId::from("v1"))
        .unwrap();
    let c_late = media_clip("late", "mv", 5_000_000, 0, 500_000);
    let c_early = media_clip("early", "mv", 0, 0, 500_000);

    project.track_mut(track_index).unwrap().clips = vec![Arc::new(c_late), Arc::new(c_early)];
    assert!(matches!(project.validate(), Err(CoreError::Validation(_))));
    project.track_mut(track_index).unwrap().clips = vec![
        Arc::new(media_clip("one", "mv", 0, 0, 1_000_000)),
        Arc::new(media_clip("two", "mv", 500_000, 0, 1_000_000)),
    ];
    assert!(matches!(project.validate(), Err(CoreError::Overlap { .. })));
    project.track_mut(track_index).unwrap().clips = vec![
        Arc::new(media_clip("one", "mv", 0, 0, 1_000_000)),
        Arc::new(media_clip("two", "mv", 1_000_000, 0, 1_000_000)),
    ];
    assert!(project.validate().is_ok());

    let mut mismatch = project.clone();
    let asset = Arc::clone(mismatch.assets.get(&AssetId::from("mv")).unwrap());
    mismatch.assets.insert(AssetId::from("wrong_key"), asset);
    assert!(matches!(mismatch.validate(), Err(CoreError::Validation(_))));
    let mut duplicate_tracks = project.clone();
    duplicate_tracks.push_track(track("v1", TrackKind::Video));
    assert!(matches!(
        duplicate_tracks.validate(),
        Err(CoreError::DuplicateId { kind: "track", .. })
    ));
}

fn coordinate_engine() -> ProjectEngine {
    let mut clip = media_clip("c1", "v1", 0, 0, 4_000_000);
    clip.transform.position = Animated::Keyframed(vec![
        Keyframe::new(0, Vec2::new(-2.75, 3.5), Interpolation::Linear),
        Keyframe::new(2_000_000, Vec2::new(4.25, -6.5), Interpolation::EaseInOut),
        Keyframe::new(4_000_000, Vec2::new(7.0, 9.0), Interpolation::Linear),
    ]);
    clip.transform.anchor = Vec2::new(0.0, 1.0);
    clip.transform.scale = Animated::Static(1.5);
    clip.transform.rotation = Animated::Static(12.5);
    clip.transform.opacity = Animated::Static(0.75);
    clip.crop = Crop {
        left: 0.125,
        right: 0.25,
        top: 0.0,
        bottom: 0.5,
    };

    engine_with(vec![
        EditCommand::AddAsset {
            asset: video_asset("v1", 10_000_000),
        },
        EditCommand::AddTrack {
            track: track("t1", TrackKind::Video),
        },
        add_clip("t1", clip),
    ])
}

#[test]
fn coordinate_contract_survives_canvas_aspect_and_proxy_metadata_changes() {
    let mut engine = coordinate_engine();
    let original_clip = clip_ref(&engine, "c1").clone();
    assert_eq!(
        original_clip.transform.sample(0).position,
        Vec2::new(-2.75, 3.5)
    );
    assert!(original_clip.transform.sample(4_000_000).position.x > 1.0);
    assert!(original_clip.transform.sample(0).position.x < -1.0);
    assert!(
        original_clip
            .transform
            .validate(original_clip.duration)
            .is_ok()
    );
    assert!(original_clip.crop.validate().is_ok());
    let midpoint = original_clip.transform.sample(1_000_000).position;
    assert!((midpoint.x - 0.75).abs() < 1e-5);
    assert!((midpoint.y - -1.5).abs() < 1e-5);

    // Changing canvas aspect ratio (16:9 -> 9:16) must not rewrite normalized values.
    let portrait = CanvasSettings {
        width: 1080,
        height: 1920,
        fps: Rational::new(30, 1),
        sample_rate: 48_000,
        color_space: ColorSpace::Bt709,
    };
    apply(
        &mut engine,
        "portrait",
        vec![EditCommand::SetCanvasSettings {
            canvas: portrait.clone(),
        }],
    );
    assert_eq!(clip_ref(&engine, "c1"), &original_clip);
    assert_eq!(
        clip_ref(&engine, "c1").transform.position.sample(1_000_000),
        midpoint
    );

    // Swapping asset metadata to proxy-like resolution must not mutate clip coordinates.
    let proxy_metadata = AssetMetadata {
        duration_us: 10_000_000,
        width: 1280,
        height: 720,
        fps: Some(Rational::new(30, 1)),
        pixel_format: PixelFormat::Yuv420p,
        video_codec: Some("h264".to_owned()),
        ..AssetMetadata::default()
    };
    apply(
        &mut engine,
        "relink proxy metadata",
        vec![EditCommand::RelinkAsset {
            asset_id: AssetId::from("v1"),
            relative_path: "v1.mp4".to_owned(),
            fallback_absolute_path: "/media/v1.mp4".to_owned(),
            metadata: proxy_metadata,
        }],
    );
    assert_eq!(clip_ref(&engine, "c1"), &original_clip);
    engine.undo().unwrap();
    assert_eq!(engine.project().canvas, portrait);
    assert_eq!(clip_ref(&engine, "c1"), &original_clip);
    engine.undo().unwrap();
    assert_eq!(engine.project().canvas, canvas());
    assert_eq!(clip_ref(&engine, "c1"), &original_clip);

    // JSON roundtrip preserves unclamped coordinates and crop fractions exactly.
    let json = to_json_string(engine.project()).unwrap();
    let parsed = from_json_str(&json).unwrap();
    let parsed_clip = parsed.find_clip(&ClipId::from("c1")).unwrap().2;
    assert_eq!(
        parsed_clip.transform.position,
        original_clip.transform.position
    );
    assert_eq!(parsed_clip.transform.anchor, original_clip.transform.anchor);
    assert_eq!(parsed_clip.crop, original_clip.crop);
    assert_eq!(parsed_clip.transform.scale, original_clip.transform.scale);
    assert_eq!(
        parsed_clip.transform.position.sample(0),
        Vec2::new(-2.75, 3.5)
    );
}
