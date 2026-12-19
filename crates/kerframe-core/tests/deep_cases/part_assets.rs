//! Asset, track, clip, canvas, effect and subtitle command coverage.

use super::support::*;

#[test]
fn add_remove_asset_roundtrip_and_reference_rejection() {
    let mut engine = engine_with(vec![]);
    let events = engine.subscribe();
    let asset = video_asset("v1", 5_000_000);
    assert_eq!(asset.status, AssetStatus::MissingMedia);
    let outcome = apply(
        &mut engine,
        "add asset",
        vec![EditCommand::AddAsset {
            asset: asset.clone(),
        }],
    );
    assert_eq!(outcome.revision, 1);
    assert_eq!(
        engine
            .project()
            .assets
            .get(&AssetId::from("v1"))
            .unwrap()
            .status,
        AssetStatus::Online
    );
    let notification = events.try_recv().unwrap();
    assert_eq!(notification.event, outcome.event);
    assert!(matches!(
        &outcome.event,
        ProjectEvent::TransactionApplied {
            changed_entities,
            ..
        } if changed_entities.assets == vec![AssetId::from("v1")]
    ));

    let error = apply_err(
        &mut engine,
        vec![EditCommand::AddAsset {
            asset: video_asset("v1", 5_000_000),
        }],
    );
    assert!(matches!(
        error,
        CoreError::DuplicateId { kind: "asset", .. }
    ));
    assert_eq!(engine.revision(), 1);

    apply(
        &mut engine,
        "track and clip",
        vec![
            EditCommand::AddTrack {
                track: track("t1", TrackKind::Video),
            },
            add_clip("t1", media_clip("c1", "v1", 0, 0, 1_000_000)),
        ],
    );
    let before = engine.project().clone();
    let error = apply_err(
        &mut engine,
        vec![EditCommand::RemoveAsset {
            asset_id: AssetId::from("v1"),
        }],
    );
    assert!(matches!(error, CoreError::Validation(_)));
    assert_eq!(engine.project(), &before);
    assert_eq!(engine.revision(), 2);

    apply(&mut engine, "remove clip", vec![remove_clip("c1")]);
    apply(
        &mut engine,
        "remove asset",
        vec![EditCommand::RemoveAsset {
            asset_id: AssetId::from("v1"),
        }],
    );
    assert!(engine.project().assets.is_empty());
    engine.undo().unwrap();
    assert_eq!(
        engine.project().find_asset(&AssetId::from("v1")),
        Some(&online_asset(asset))
    );
    engine.redo().unwrap();
    assert!(engine.project().assets.is_empty());
    let error = apply_err(
        &mut engine,
        vec![EditCommand::RemoveAsset {
            asset_id: AssetId::from("v1"),
        }],
    );
    assert!(matches!(error, CoreError::UnknownAsset(_)));
}

#[test]
fn relink_asset_updates_and_undo_restores_exact_state() {
    let mut project = Project::new(canvas());
    let mut old_asset = video_asset("v1", 5_000_000);
    old_asset.status = AssetStatus::MissingMedia;
    old_asset.relative_path = "old/v1.mp4".to_owned();
    old_asset.fallback_absolute_path = "/old/v1.mp4".to_owned();
    project.insert_asset(old_asset.clone());
    let mut engine = ProjectEngine::new(project).unwrap();
    let events = engine.subscribe();

    let new_metadata = AssetMetadata {
        duration_us: 8_000_000,
        width: 1280,
        height: 720,
        fps: Some(Rational::new(60, 1)),
        audio_streams: vec![audio_stream(1)],
        ..AssetMetadata::default()
    };
    let outcome = apply(
        &mut engine,
        "relink",
        vec![EditCommand::RelinkAsset {
            asset_id: AssetId::from("v1"),
            relative_path: "new/v1.mp4".to_owned(),
            fallback_absolute_path: "/new/v1.mp4".to_owned(),
            metadata: new_metadata.clone(),
        }],
    );
    let linked = engine.project().assets.get(&AssetId::from("v1")).unwrap();
    assert_eq!(linked.status, AssetStatus::Online);
    assert_eq!(linked.relative_path, "new/v1.mp4");
    assert_eq!(linked.fallback_absolute_path, "/new/v1.mp4");
    assert_eq!(linked.metadata, new_metadata);
    assert_eq!(linked.id, AssetId::from("v1"));
    let notification = events.try_recv().unwrap();
    assert_eq!(notification.event, outcome.event);
    assert!(matches!(
        &outcome.event,
        ProjectEvent::TransactionApplied {
            changed_entities,
            ..
        } if changed_entities.assets == vec![AssetId::from("v1")]
    ));

    engine.undo().unwrap();
    let reverted = engine.project().assets.get(&AssetId::from("v1")).unwrap();
    assert_eq!(reverted.as_ref(), &old_asset);
    assert_eq!(reverted.status, AssetStatus::MissingMedia);
    engine.redo().unwrap();
    let relinked = engine.project().assets.get(&AssetId::from("v1")).unwrap();
    assert_eq!(relinked.status, AssetStatus::Online);
    assert_eq!(relinked.relative_path, "new/v1.mp4");
    assert_eq!(relinked.metadata, new_metadata);

    let before_invalid = engine.project().clone();
    let revision = engine.revision();
    let invalid_relinks = vec![
        ("".to_owned(), "".to_owned(), new_metadata),
        (
            "x.mp4".to_owned(),
            "".to_owned(),
            AssetMetadata {
                duration_us: 0,
                width: 320,
                height: 180,
                ..AssetMetadata::default()
            },
        ),
        (
            "x.mp4".to_owned(),
            "".to_owned(),
            AssetMetadata {
                duration_us: 1_000_000,
                width: 0,
                height: 180,
                ..AssetMetadata::default()
            },
        ),
    ];
    for (relative_path, fallback_absolute_path, metadata) in invalid_relinks {
        let error = apply_err(
            &mut engine,
            vec![EditCommand::RelinkAsset {
                asset_id: AssetId::from("v1"),
                relative_path,
                fallback_absolute_path,
                metadata,
            }],
        );
        assert!(matches!(error, CoreError::Validation(_)));
        assert_eq!(engine.project(), &before_invalid);
        assert_eq!(engine.revision(), revision);
    }
    let error = apply_err(
        &mut engine,
        vec![EditCommand::RelinkAsset {
            asset_id: AssetId::from("missing"),
            relative_path: "x.mp4".to_owned(),
            fallback_absolute_path: "".to_owned(),
            metadata: video_metadata(1_000_000),
        }],
    );
    assert!(matches!(error, CoreError::UnknownAsset(_)));

    // Relinking an Online asset and undoing restores the previous Online state exactly.
    let before_second = engine.project().clone();
    apply(
        &mut engine,
        "relink online",
        vec![EditCommand::RelinkAsset {
            asset_id: AssetId::from("v1"),
            relative_path: "third/v1.mp4".to_owned(),
            fallback_absolute_path: "".to_owned(),
            metadata: video_metadata(6_000_000),
        }],
    );
    assert_eq!(
        engine
            .project()
            .assets
            .get(&AssetId::from("v1"))
            .unwrap()
            .status,
        AssetStatus::Online
    );
    engine.undo().unwrap();
    assert_eq!(engine.project(), &before_second);
}

#[test]
fn add_remove_track_restores_clips_and_original_index() {
    let mut engine = engine_with(vec![
        EditCommand::AddAsset {
            asset: video_asset("v1", 10_000_000),
        },
        EditCommand::AddTrack {
            track: track("t1", TrackKind::Video),
        },
        EditCommand::AddTrack {
            track: track("t2", TrackKind::Video),
        },
        EditCommand::AddTrack {
            track: track("t3", TrackKind::Video),
        },
        add_clip("t2", media_clip("c1", "v1", 1_000_000, 0, 2_000_000)),
        add_clip("t2", media_clip("c2", "v1", 4_000_000, 0, 1_000_000)),
        EditCommand::AddEffect {
            clip_id: ClipId::from("c1"),
            effect: blur_effect("fx1"),
            index: None,
        },
    ]);
    let before = engine.project().clone();
    let error = apply_err(
        &mut engine,
        vec![EditCommand::AddTrack {
            track: track("t1", TrackKind::Video),
        }],
    );
    assert!(matches!(
        error,
        CoreError::DuplicateId { kind: "track", .. }
    ));
    let error = apply_err(
        &mut engine,
        vec![EditCommand::RemoveTrack {
            track_id: TrackId::from("missing"),
        }],
    );
    assert!(matches!(error, CoreError::UnknownTrack(_)));

    apply(
        &mut engine,
        "remove middle",
        vec![EditCommand::RemoveTrack {
            track_id: TrackId::from("t2"),
        }],
    );
    assert_eq!(
        track_ids(&engine),
        vec![TrackId::from("t1"), TrackId::from("t3")]
    );
    assert!(engine.project().find_clip(&ClipId::from("c1")).is_none());
    engine.undo().unwrap();
    assert_eq!(engine.project(), &before);
    assert_eq!(engine.project().timeline.tracks[1].clips.len(), 2);
    assert_eq!(effect_ids(&engine, "c1"), vec![EffectId::from("fx1")]);
    engine.redo().unwrap();
    assert_eq!(
        track_ids(&engine),
        vec![TrackId::from("t1"), TrackId::from("t3")]
    );

    engine.undo().unwrap();
    apply(
        &mut engine,
        "remove first",
        vec![EditCommand::RemoveTrack {
            track_id: TrackId::from("t1"),
        }],
    );
    assert_eq!(
        track_ids(&engine),
        vec![TrackId::from("t2"), TrackId::from("t3")]
    );
    engine.undo().unwrap();
    assert_eq!(engine.project(), &before);
    assert_eq!(engine.project().timeline.tracks[0].id, TrackId::from("t1"));

    // A track carrying clips can be added and removed as one entity.
    let mut track_with_clip = track("t4", TrackKind::Video);
    track_with_clip
        .clips
        .push(Arc::new(media_clip("c4", "v1", 0, 0, 1_000_000)));
    apply(
        &mut engine,
        "add track with clip",
        vec![EditCommand::AddTrack {
            track: track_with_clip,
        }],
    );
    assert_eq!(
        clip_ref(&engine, "c4").asset_id().cloned(),
        Some(AssetId::from("v1"))
    );
    engine.undo().unwrap();
    assert_eq!(engine.project(), &before);
}

#[test]
fn reorder_track_bounds_composition_order_and_undo() {
    let mut engine = engine_with(vec![
        EditCommand::AddTrack {
            track: track("bottom", TrackKind::Video),
        },
        EditCommand::AddTrack {
            track: track("middle", TrackKind::OverlayText),
        },
        EditCommand::AddTrack {
            track: track("top", TrackKind::Video),
        },
    ]);
    let original = engine.project().clone();
    for bad in [3usize, 4, usize::MAX] {
        let error = apply_err(
            &mut engine,
            vec![EditCommand::ReorderTrack {
                track_id: TrackId::from("bottom"),
                new_index: bad,
            }],
        );
        assert!(matches!(error, CoreError::Validation(_)));
        assert_eq!(engine.project(), &original);
        assert_eq!(engine.revision(), 1);
    }
    let error = apply_err(
        &mut engine,
        vec![EditCommand::ReorderTrack {
            track_id: TrackId::from("missing"),
            new_index: 0,
        }],
    );
    assert!(matches!(error, CoreError::UnknownTrack(_)));

    // Timeline order is bottom-to-top composition order.
    apply(
        &mut engine,
        "bottom to top",
        vec![EditCommand::ReorderTrack {
            track_id: TrackId::from("bottom"),
            new_index: 2,
        }],
    );
    assert_eq!(
        track_ids(&engine),
        vec![
            TrackId::from("middle"),
            TrackId::from("top"),
            TrackId::from("bottom")
        ]
    );
    engine.undo().unwrap();
    assert_eq!(engine.project(), &original);
    engine.redo().unwrap();
    assert_eq!(
        track_ids(&engine),
        vec![
            TrackId::from("middle"),
            TrackId::from("top"),
            TrackId::from("bottom")
        ]
    );

    apply(
        &mut engine,
        "bottom to middle",
        vec![EditCommand::ReorderTrack {
            track_id: TrackId::from("bottom"),
            new_index: 1,
        }],
    );
    assert_eq!(
        track_ids(&engine),
        vec![
            TrackId::from("middle"),
            TrackId::from("bottom"),
            TrackId::from("top")
        ]
    );
    apply(
        &mut engine,
        "top to bottom",
        vec![EditCommand::ReorderTrack {
            track_id: TrackId::from("top"),
            new_index: 0,
        }],
    );
    assert_eq!(
        track_ids(&engine),
        vec![
            TrackId::from("top"),
            TrackId::from("middle"),
            TrackId::from("bottom")
        ]
    );
    apply(
        &mut engine,
        "noop same index",
        vec![EditCommand::ReorderTrack {
            track_id: TrackId::from("top"),
            new_index: 0,
        }],
    );
    assert_eq!(
        track_ids(&engine),
        vec![
            TrackId::from("top"),
            TrackId::from("middle"),
            TrackId::from("bottom")
        ]
    );
}

#[test]
fn add_remove_move_clip_validation_sorted_insert_and_undo() {
    let mut engine = engine_with(vec![
        EditCommand::AddAsset {
            asset: video_asset("v1", 10_000_000),
        },
        EditCommand::AddAsset {
            asset: audio_asset("a1", 3_000_000, 1),
        },
        EditCommand::AddTrack {
            track: track("v1", TrackKind::Video),
        },
        EditCommand::AddTrack {
            track: track("v2", TrackKind::Video),
        },
        EditCommand::AddTrack {
            track: track("a1", TrackKind::Audio),
        },
        EditCommand::AddTrack {
            track: track("txt", TrackKind::OverlayText),
        },
        EditCommand::AddTrack {
            track: track("txt2", TrackKind::OverlayText),
        },
    ]);
    let base = engine.project().clone();

    let error = apply_err(
        &mut engine,
        vec![add_clip("nope", media_clip("c1", "v1", 0, 0, 1_000_000))],
    );
    assert!(matches!(error, CoreError::UnknownTrack(_)));
    let error = apply_err(
        &mut engine,
        vec![add_clip("a1", media_clip("bad_v", "v1", 0, 0, 1_000_000))],
    );
    assert!(matches!(error, CoreError::Validation(_)));
    let error = apply_err(
        &mut engine,
        vec![add_clip("v1", media_clip("bad_a", "a1", 0, 0, 1_000_000))],
    );
    assert!(matches!(error, CoreError::Validation(_)));
    let error = apply_err(
        &mut engine,
        vec![add_clip("v1", plain_text_clip("bad_t", "hi", 0, 1_000_000))],
    );
    assert!(matches!(error, CoreError::Validation(_)));
    assert_eq!(engine.project(), &base);

    // Clips are inserted sorted by timeline_start.
    apply(
        &mut engine,
        "add c2",
        vec![add_clip(
            "v1",
            media_clip("c2", "v1", 3_000_000, 0, 1_000_000),
        )],
    );
    apply(
        &mut engine,
        "add c1",
        vec![add_clip(
            "v1",
            media_clip("c1", "v1", 1_000_000, 0, 1_000_000),
        )],
    );
    let clips = &engine.project().timeline.tracks[0].clips;
    assert_eq!(
        clips.iter().map(|clip| clip.id.clone()).collect::<Vec<_>>(),
        vec![ClipId::from("c1"), ClipId::from("c2")]
    );

    let before = engine.project().clone();
    let error = apply_err(
        &mut engine,
        vec![add_clip(
            "v1",
            media_clip("c_overlap", "v1", 1_500_000, 0, 1_000_000),
        )],
    );
    assert!(matches!(error, CoreError::Overlap { .. }));
    let error = apply_err(
        &mut engine,
        vec![add_clip("v2", media_clip("c1", "v1", 0, 0, 1_000_000))],
    );
    assert!(matches!(error, CoreError::DuplicateId { kind: "clip", .. }));
    let error = apply_err(
        &mut engine,
        vec![add_clip("v1", media_clip("", "v1", 0, 0, 1_000_000))],
    );
    assert!(matches!(error, CoreError::Validation(_)));
    assert_eq!(engine.project(), &before);

    let mut bad_audio = media_clip("ba", "a1", 0, 0, 1_000_000);
    bad_audio.audio.stream_index = 0;
    let error = apply_err(&mut engine, vec![add_clip("a1", bad_audio)]);
    assert!(matches!(error, CoreError::Validation(_)));
    let mut good_audio = media_clip("ga", "a1", 0, 0, 1_000_000);
    good_audio.audio.stream_index = 1;
    apply(
        &mut engine,
        "add audio clip",
        vec![add_clip("a1", good_audio)],
    );

    let text = plain_text_clip("t1", "hello", 0, 1_000_000);
    apply(&mut engine, "add text", vec![add_clip("txt", text.clone())]);
    let error = apply_err(&mut engine, vec![add_clip("txt", text)]);
    assert!(matches!(error, CoreError::DuplicateId { kind: "clip", .. }));
    let error = apply_err(
        &mut engine,
        vec![add_clip(
            "txt",
            plain_text_clip("t2", "hello", 500_000, 1_000_000),
        )],
    );
    assert!(matches!(error, CoreError::Overlap { .. }));

    let before_move = engine.project().clone();
    let error = apply_err(
        &mut engine,
        vec![EditCommand::MoveClip {
            clip_id: ClipId::from("missing"),
            target_track_id: TrackId::from("v2"),
            timeline_start: 0,
        }],
    );
    assert!(matches!(error, CoreError::UnknownClip(_)));
    let error = apply_err(
        &mut engine,
        vec![EditCommand::MoveClip {
            clip_id: ClipId::from("c1"),
            target_track_id: TrackId::from("missing"),
            timeline_start: 0,
        }],
    );
    assert!(matches!(error, CoreError::UnknownTrack(_)));
    let error = apply_err(
        &mut engine,
        vec![EditCommand::MoveClip {
            clip_id: ClipId::from("c1"),
            target_track_id: TrackId::from("v2"),
            timeline_start: -1,
        }],
    );
    assert!(matches!(error, CoreError::Validation(_)));
    let error = apply_err(
        &mut engine,
        vec![EditCommand::MoveClip {
            clip_id: ClipId::from("c1"),
            target_track_id: TrackId::from("v1"),
            timeline_start: 2_500_000,
        }],
    );
    assert!(matches!(error, CoreError::Overlap { .. }));
    let error = apply_err(
        &mut engine,
        vec![EditCommand::MoveClip {
            clip_id: ClipId::from("c1"),
            target_track_id: TrackId::from("a1"),
            timeline_start: 0,
        }],
    );
    assert!(matches!(error, CoreError::Validation(_)));
    let error = apply_err(
        &mut engine,
        vec![EditCommand::MoveClip {
            clip_id: ClipId::from("ga"),
            target_track_id: TrackId::from("v2"),
            timeline_start: 0,
        }],
    );
    assert!(matches!(error, CoreError::Validation(_)));
    let error = apply_err(
        &mut engine,
        vec![EditCommand::MoveClip {
            clip_id: ClipId::from("t1"),
            target_track_id: TrackId::from("v2"),
            timeline_start: 0,
        }],
    );
    assert!(matches!(error, CoreError::Validation(_)));
    let error = apply_err(
        &mut engine,
        vec![EditCommand::MoveClip {
            clip_id: ClipId::from("c1"),
            target_track_id: TrackId::from("v2"),
            timeline_start: i64::MAX,
        }],
    );
    assert!(matches!(error, CoreError::Validation(_)));
    assert_eq!(engine.project(), &before_move);

    // Move across compatible tracks preserves source_in/duration and clip-local animation.
    apply(
        &mut engine,
        "animate c1",
        vec![
            add_vec2_kf(
                "c1",
                AnimatedProperty::TransformPosition,
                250_000,
                Vec2::new(-0.5, 0.25),
            ),
            add_vec2_kf(
                "c1",
                AnimatedProperty::TransformPosition,
                750_000,
                Vec2::new(1.5, 0.25),
            ),
        ],
    );
    let c1_before = clip_ref(&engine, "c1").clone();
    apply(
        &mut engine,
        "move c1 to v2",
        vec![EditCommand::MoveClip {
            clip_id: ClipId::from("c1"),
            target_track_id: TrackId::from("v2"),
            timeline_start: 250_000,
        }],
    );
    let (moved_track, _, moved) = engine.project().find_clip(&ClipId::from("c1")).unwrap();
    assert_eq!(moved_track.id, TrackId::from("v2"));
    assert_eq!(moved.timeline_start, 250_000);
    assert_eq!(moved.source_in, c1_before.source_in);
    assert_eq!(moved.duration, c1_before.duration);
    assert_eq!(moved.transform.position, c1_before.transform.position);
    assert_eq!(moved.transform.position.sample(0), Vec2::new(-0.5, 0.25));
    engine.undo().unwrap();
    assert_eq!(
        engine
            .project()
            .find_clip(&ClipId::from("c1"))
            .unwrap()
            .0
            .id,
        TrackId::from("v1")
    );
    assert_eq!(clip_ref(&engine, "c1").timeline_start, 1_000_000);
    engine.redo().unwrap();
    assert_eq!(
        engine
            .project()
            .find_clip(&ClipId::from("c1"))
            .unwrap()
            .0
            .id,
        TrackId::from("v2")
    );

    apply(
        &mut engine,
        "move text",
        vec![EditCommand::MoveClip {
            clip_id: ClipId::from("t1"),
            target_track_id: TrackId::from("txt2"),
            timeline_start: 5_000_000,
        }],
    );
    assert_eq!(
        engine
            .project()
            .find_clip(&ClipId::from("t1"))
            .unwrap()
            .0
            .id,
        TrackId::from("txt2")
    );
    engine.undo().unwrap();
    assert_eq!(
        engine
            .project()
            .find_clip(&ClipId::from("t1"))
            .unwrap()
            .0
            .id,
        TrackId::from("txt")
    );

    let error = apply_err(&mut engine, vec![remove_clip("missing")]);
    assert!(matches!(error, CoreError::UnknownClip(_)));
    let before_remove = engine.project().clone();
    apply(&mut engine, "remove c2", vec![remove_clip("c2")]);
    assert!(engine.project().find_clip(&ClipId::from("c2")).is_none());
    engine.undo().unwrap();
    assert_eq!(engine.project(), &before_remove);
    engine.redo().unwrap();
    assert!(engine.project().find_clip(&ClipId::from("c2")).is_none());
}

#[test]
fn set_canvas_settings_validation_undo_and_normalized_values_unchanged() {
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
            effect: blur_effect("fx1"),
            index: None,
        },
        add_vec2_kf(
            "c1",
            AnimatedProperty::TransformPosition,
            0,
            Vec2::new(-2.5, 3.25),
        ),
        add_vec2_kf(
            "c1",
            AnimatedProperty::TransformPosition,
            4_000_000,
            Vec2::new(4.0, -1.75),
        ),
        set_prop(PropertyChange::TransformAnchor {
            clip_id: ClipId::from("c1"),
            value: Vec2::new(0.25, 0.75),
        }),
        set_prop(PropertyChange::Crop {
            clip_id: ClipId::from("c1"),
            value: Crop {
                left: 0.1,
                right: 0.2,
                top: 0.05,
                bottom: 0.15,
            },
        }),
        set_prop(PropertyChange::TransformScale {
            clip_id: ClipId::from("c1"),
            value: 1.75,
        }),
        set_prop(PropertyChange::Opacity {
            clip_id: ClipId::from("c1"),
            value: 0.8,
        }),
        set_prop(PropertyChange::TransformRotation {
            clip_id: ClipId::from("c1"),
            value: 33.5,
        }),
        float_kf(
            "c1",
            AnimatedProperty::EffectParam {
                effect_id: EffectId::from("fx1"),
                param: EffectParam::Radius,
            },
            0,
            1.0,
        ),
        float_kf(
            "c1",
            AnimatedProperty::EffectParam {
                effect_id: EffectId::from("fx1"),
                param: EffectParam::Radius,
            },
            4_000_000,
            9.0,
        ),
    ]);
    let clip_before = clip_ref(&engine, "c1").clone();
    let canvas_before = engine.project().canvas.clone();
    let new_canvas = CanvasSettings {
        width: 1080,
        height: 1920,
        fps: Rational::new(24_000, 1001),
        sample_rate: 44_100,
        color_space: ColorSpace::Bt709,
    };
    apply(
        &mut engine,
        "portrait canvas",
        vec![EditCommand::SetCanvasSettings {
            canvas: new_canvas.clone(),
        }],
    );
    assert_eq!(engine.project().canvas, new_canvas);
    assert_eq!(clip_ref(&engine, "c1"), &clip_before);
    engine.undo().unwrap();
    assert_eq!(engine.project().canvas, canvas_before);
    assert_eq!(clip_ref(&engine, "c1"), &clip_before);
    engine.redo().unwrap();
    assert_eq!(engine.project().canvas, new_canvas);

    let invalid_canvases = vec![
        CanvasSettings {
            width: 0,
            ..new_canvas.clone()
        },
        CanvasSettings {
            height: 0,
            ..new_canvas.clone()
        },
        CanvasSettings {
            width: 641,
            ..new_canvas.clone()
        },
        CanvasSettings {
            height: 361,
            ..new_canvas.clone()
        },
        CanvasSettings {
            fps: Rational::new(0, 1),
            ..new_canvas.clone()
        },
        CanvasSettings {
            fps: Rational::new(30, 0),
            ..new_canvas.clone()
        },
        CanvasSettings {
            width: new_canvas.width,
            height: new_canvas.height,
            fps: new_canvas.fps,
            sample_rate: 0,
            color_space: new_canvas.color_space,
        },
    ];
    let before_invalid = engine.project().clone();
    let revision = engine.revision();
    for invalid in invalid_canvases {
        let error = apply_err(
            &mut engine,
            vec![EditCommand::SetCanvasSettings { canvas: invalid }],
        );
        assert!(matches!(error, CoreError::Validation(_)));
        assert_eq!(engine.project(), &before_invalid);
        assert_eq!(engine.revision(), revision);
    }
    apply(
        &mut engine,
        "tiny canvas",
        vec![EditCommand::SetCanvasSettings {
            canvas: CanvasSettings {
                width: 2,
                height: 2,
                ..new_canvas
            },
        }],
    );
    assert_eq!(
        (
            engine.project().canvas.width,
            engine.project().canvas.height
        ),
        (2, 2)
    );
    assert_eq!(clip_ref(&engine, "c1"), &clip_before);
}

#[test]
fn add_remove_reorder_effect_bounds_uniqueness_and_undo() {
    let mut engine = engine_with(vec![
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
    ]);
    let base = engine.project().clone();
    let error = apply_err(
        &mut engine,
        vec![EditCommand::AddEffect {
            clip_id: ClipId::from("nope"),
            effect: blur_effect("fx"),
            index: None,
        }],
    );
    assert!(matches!(error, CoreError::UnknownClip(_)));
    let error = apply_err(
        &mut engine,
        vec![EditCommand::AddEffect {
            clip_id: ClipId::from("c1"),
            effect: blur_effect("fx"),
            index: Some(1),
        }],
    );
    assert!(matches!(error, CoreError::Validation(_)));
    let error = apply_err(
        &mut engine,
        vec![EditCommand::AddEffect {
            clip_id: ClipId::from("c1"),
            effect: Effect::new(
                EffectId::from(""),
                EffectKind::DualKawaseBlur {
                    radius: Animated::Static(1.0),
                },
            ),
            index: None,
        }],
    );
    assert!(matches!(error, CoreError::Validation(_)));
    let error = apply_err(
        &mut engine,
        vec![EditCommand::AddEffect {
            clip_id: ClipId::from("c1"),
            effect: Effect::new(
                EffectId::from("bad"),
                EffectKind::DualKawaseBlur {
                    radius: Animated::Static(-1.0),
                },
            ),
            index: None,
        }],
    );
    assert!(matches!(error, CoreError::Validation(_)));
    let bad_blur = Effect::new(
        EffectId::from("badkf"),
        EffectKind::DualKawaseBlur {
            radius: Animated::Keyframed(vec![Keyframe::new(
                5_000_000,
                1.0_f32,
                Interpolation::Linear,
            )]),
        },
    );
    let error = apply_err(
        &mut engine,
        vec![EditCommand::AddEffect {
            clip_id: ClipId::from("c1"),
            effect: bad_blur,
            index: None,
        }],
    );
    assert!(matches!(error, CoreError::Validation(_)));
    assert_eq!(engine.project(), &base);

    apply(
        &mut engine,
        "add fx1",
        vec![EditCommand::AddEffect {
            clip_id: ClipId::from("c1"),
            effect: blur_effect("fx1"),
            index: None,
        }],
    );
    apply(
        &mut engine,
        "add fx3",
        vec![EditCommand::AddEffect {
            clip_id: ClipId::from("c1"),
            effect: shadow_effect("fx3"),
            index: None,
        }],
    );
    apply(
        &mut engine,
        "insert fx2 at 1",
        vec![EditCommand::AddEffect {
            clip_id: ClipId::from("c1"),
            effect: color_grade_effect("fx2"),
            index: Some(1),
        }],
    );
    assert_eq!(
        effect_ids(&engine, "c1"),
        vec![
            EffectId::from("fx1"),
            EffectId::from("fx2"),
            EffectId::from("fx3")
        ]
    );

    let error = apply_err(
        &mut engine,
        vec![EditCommand::AddEffect {
            clip_id: ClipId::from("c2"),
            effect: blur_effect("fx1"),
            index: None,
        }],
    );
    assert!(matches!(
        error,
        CoreError::DuplicateId { kind: "effect", .. }
    ));

    let error = apply_err(
        &mut engine,
        vec![EditCommand::RemoveEffect {
            clip_id: ClipId::from("c1"),
            effect_id: EffectId::from("nope"),
        }],
    );
    assert!(matches!(error, CoreError::UnknownEffect(_)));
    let error = apply_err(
        &mut engine,
        vec![EditCommand::RemoveEffect {
            clip_id: ClipId::from("c2"),
            effect_id: EffectId::from("fx1"),
        }],
    );
    assert!(matches!(error, CoreError::UnknownEffect(_)));
    let before_remove = engine.project().clone();
    apply(
        &mut engine,
        "remove middle effect",
        vec![EditCommand::RemoveEffect {
            clip_id: ClipId::from("c1"),
            effect_id: EffectId::from("fx2"),
        }],
    );
    assert_eq!(
        effect_ids(&engine, "c1"),
        vec![EffectId::from("fx1"), EffectId::from("fx3")]
    );
    engine.undo().unwrap();
    assert_eq!(engine.project(), &before_remove);
    engine.redo().unwrap();
    assert_eq!(
        effect_ids(&engine, "c1"),
        vec![EffectId::from("fx1"), EffectId::from("fx3")]
    );
    engine.undo().unwrap();

    let error = apply_err(
        &mut engine,
        vec![EditCommand::ReorderEffect {
            clip_id: ClipId::from("c1"),
            effect_id: EffectId::from("fx1"),
            new_index: 3,
        }],
    );
    assert!(matches!(error, CoreError::Validation(_)));
    let error = apply_err(
        &mut engine,
        vec![EditCommand::ReorderEffect {
            clip_id: ClipId::from("c1"),
            effect_id: EffectId::from("fx1"),
            new_index: usize::MAX,
        }],
    );
    assert!(matches!(error, CoreError::Validation(_)));
    let error = apply_err(
        &mut engine,
        vec![EditCommand::ReorderEffect {
            clip_id: ClipId::from("c1"),
            effect_id: EffectId::from("nope"),
            new_index: 0,
        }],
    );
    assert!(matches!(error, CoreError::UnknownEffect(_)));
    let before_reorder = engine.project().clone();
    apply(
        &mut engine,
        "reorder fx1 to end",
        vec![EditCommand::ReorderEffect {
            clip_id: ClipId::from("c1"),
            effect_id: EffectId::from("fx1"),
            new_index: 2,
        }],
    );
    assert_eq!(
        effect_ids(&engine, "c1"),
        vec![
            EffectId::from("fx2"),
            EffectId::from("fx3"),
            EffectId::from("fx1")
        ]
    );
    engine.undo().unwrap();
    assert_eq!(engine.project(), &before_reorder);
    engine.redo().unwrap();
    assert_eq!(
        effect_ids(&engine, "c1"),
        vec![
            EffectId::from("fx2"),
            EffectId::from("fx3"),
            EffectId::from("fx1")
        ]
    );
}

#[test]
fn import_subtitles_validation_sorted_insert_and_undo() {
    let mut engine = engine_with(vec![
        EditCommand::AddAsset {
            asset: video_asset("v1", 10_000_000),
        },
        EditCommand::AddTrack {
            track: track("v1", TrackKind::Video),
        },
        EditCommand::AddTrack {
            track: track("txt", TrackKind::OverlayText),
        },
        add_clip("txt", plain_text_clip("existing", "existing", 0, 1_000_000)),
    ]);
    let base = engine.project().clone();
    let s1 = plain_text_clip("s1", "one", 2_000_000, 1_000_000);
    let s2 = plain_text_clip("s2", "two", 1_000_000, 500_000);
    let error = apply_err(
        &mut engine,
        vec![EditCommand::ImportSubtitles {
            track_id: TrackId::from("v1"),
            clips: vec![s1.clone()],
        }],
    );
    assert!(matches!(error, CoreError::Validation(_)));
    let error = apply_err(
        &mut engine,
        vec![EditCommand::ImportSubtitles {
            track_id: TrackId::from("txt"),
            clips: vec![],
        }],
    );
    assert!(matches!(error, CoreError::Validation(_)));
    let error = apply_err(
        &mut engine,
        vec![EditCommand::ImportSubtitles {
            track_id: TrackId::from("missing"),
            clips: vec![s1.clone()],
        }],
    );
    assert!(matches!(error, CoreError::UnknownTrack(_)));
    let error = apply_err(
        &mut engine,
        vec![EditCommand::ImportSubtitles {
            track_id: TrackId::from("txt"),
            clips: vec![media_clip("m1", "v1", 5_000_000, 0, 500_000)],
        }],
    );
    assert!(matches!(error, CoreError::Validation(_)));
    let mut both = plain_text_clip("both", "both", 5_000_000, 500_000);
    both.content = ClipContent::Adjustment;
    let error = apply_err(
        &mut engine,
        vec![EditCommand::ImportSubtitles {
            track_id: TrackId::from("txt"),
            clips: vec![both],
        }],
    );
    assert!(matches!(error, CoreError::Validation(_)));
    let mut bad_source = plain_text_clip("bad_source", "x", 5_000_000, 500_000);
    bad_source.source_in = 100;
    let error = apply_err(
        &mut engine,
        vec![EditCommand::ImportSubtitles {
            track_id: TrackId::from("txt"),
            clips: vec![bad_source],
        }],
    );
    assert!(matches!(error, CoreError::Validation(_)));
    let error = apply_err(
        &mut engine,
        vec![EditCommand::ImportSubtitles {
            track_id: TrackId::from("txt"),
            clips: vec![s1.clone(), s1.clone()],
        }],
    );
    assert!(matches!(error, CoreError::DuplicateId { kind: "clip", .. }));
    let error = apply_err(
        &mut engine,
        vec![EditCommand::ImportSubtitles {
            track_id: TrackId::from("txt"),
            clips: vec![plain_text_clip("existing", "dup", 5_000_000, 500_000)],
        }],
    );
    assert!(matches!(error, CoreError::DuplicateId { kind: "clip", .. }));
    let error = apply_err(
        &mut engine,
        vec![EditCommand::ImportSubtitles {
            track_id: TrackId::from("txt"),
            clips: vec![
                plain_text_clip("a", "a", 1_200_000, 1_000_000),
                plain_text_clip("b", "b", 1_500_000, 500_000),
            ],
        }],
    );
    assert!(matches!(error, CoreError::Overlap { .. }));
    let error = apply_err(
        &mut engine,
        vec![EditCommand::ImportSubtitles {
            track_id: TrackId::from("txt"),
            clips: vec![plain_text_clip("c", "c", 500_000, 1_000_000)],
        }],
    );
    assert!(matches!(error, CoreError::Overlap { .. }));
    assert_eq!(engine.project(), &base);
    assert_eq!(engine.revision(), 1);

    apply(
        &mut engine,
        "import",
        vec![EditCommand::ImportSubtitles {
            track_id: TrackId::from("txt"),
            clips: vec![s1, s2],
        }],
    );
    let clips = &engine.project().timeline.tracks[1].clips;
    assert_eq!(
        clips.iter().map(|clip| clip.id.clone()).collect::<Vec<_>>(),
        vec![
            ClipId::from("existing"),
            ClipId::from("s2"),
            ClipId::from("s1")
        ]
    );
    engine.undo().unwrap();
    assert_eq!(engine.project(), &base);
    engine.redo().unwrap();
    assert!(engine.project().find_clip(&ClipId::from("s1")).is_some());
    assert!(engine.project().find_clip(&ClipId::from("s2")).is_some());
}
