//! Atomic multi-step transactions, events, revisions, redo clearing and retired IDs.

use super::support::*;

#[test]
fn swap_clips_across_tracks_in_atomic_transaction_and_undo() {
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
        add_clip("t1", media_clip("a", "v1", 0, 0, 2_000_000)),
        add_clip("t2", media_clip("b", "v1", 1_000_000, 2_000_000, 2_000_000)),
    ]);
    let original = engine.project().clone();
    apply(
        &mut engine,
        "swap tracks",
        vec![
            EditCommand::MoveClip {
                clip_id: ClipId::from("a"),
                target_track_id: TrackId::from("t2"),
                timeline_start: 1_000_000,
            },
            EditCommand::MoveClip {
                clip_id: ClipId::from("b"),
                target_track_id: TrackId::from("t1"),
                timeline_start: 0,
            },
        ],
    );
    assert_eq!(
        engine.project().find_clip(&ClipId::from("a")).unwrap().0.id,
        TrackId::from("t2")
    );
    assert_eq!(
        engine.project().find_clip(&ClipId::from("b")).unwrap().0.id,
        TrackId::from("t1")
    );
    assert_eq!(clip_ref(&engine, "a").timeline_start, 1_000_000);
    assert_eq!(clip_ref(&engine, "b").timeline_start, 0);
    assert_eq!(clip_ref(&engine, "b").source_in, 2_000_000);
    engine.undo().unwrap();
    assert_eq!(engine.project(), &original);
    engine.redo().unwrap();
    assert_eq!(
        engine.project().find_clip(&ClipId::from("a")).unwrap().0.id,
        TrackId::from("t2")
    );

    // A multi-step transaction whose final state overlaps is rejected atomically.
    let before_failed = engine.project().clone();
    let revision = engine.revision();
    let undo_depth = engine.undo_depth();
    let error = apply_err(
        &mut engine,
        vec![
            EditCommand::MoveClip {
                clip_id: ClipId::from("a"),
                target_track_id: TrackId::from("t1"),
                timeline_start: 0,
            },
            EditCommand::MoveClip {
                clip_id: ClipId::from("b"),
                target_track_id: TrackId::from("t1"),
                timeline_start: 0,
            },
        ],
    );
    assert!(matches!(error, CoreError::Overlap { .. }));
    assert_eq!(engine.project(), &before_failed);
    assert_eq!(engine.revision(), revision);
    assert_eq!(engine.undo_depth(), undo_depth);
}

fn history_engine() -> ProjectEngine {
    engine_with(vec![
        EditCommand::AddAsset {
            asset: video_asset("v1", 10_000_000),
        },
        EditCommand::AddTrack {
            track: track("t1", TrackKind::Video),
        },
        add_clip("t1", media_clip("c1", "v1", 0, 0, 4_000_000)),
    ])
}

fn history_with_redo() -> ProjectEngine {
    let mut engine = history_engine();
    apply(
        &mut engine,
        "opacity",
        vec![set_prop(PropertyChange::Opacity {
            clip_id: ClipId::from("c1"),
            value: 0.8,
        })],
    );
    apply(
        &mut engine,
        "disable",
        vec![set_prop(PropertyChange::ClipEnabled {
            clip_id: ClipId::from("c1"),
            enabled: false,
        })],
    );
    assert!(engine.undo().is_ok());

    engine
}

#[test]
fn failed_transaction_preserves_state_history_and_subscribers() {
    let mut engine = history_with_redo();
    let events = engine.subscribe();

    let project_before = engine.project().clone();
    let revision_before = engine.revision();
    let undo_depth_before = engine.undo_depth();
    let redo_depth_before = engine.redo_depth();
    let undo_label_before = engine.undo_label().map(str::to_owned);
    let redo_label_before = engine.redo_label().map(str::to_owned);
    let snapshot_before = engine.snapshot();
    assert_eq!(redo_depth_before, 1);

    let error = apply_err(
        &mut engine,
        vec![
            set_prop(PropertyChange::Opacity {
                clip_id: ClipId::from("c1"),
                value: 0.1,
            }),
            add_clip("t1", media_clip("overlap", "v1", 1_000_000, 0, 1_000_000)),
            EditCommand::AddTrack {
                track: track("never", TrackKind::Video),
            },
        ],
    );
    assert!(matches!(error, CoreError::Overlap { .. }));
    assert_eq!(engine.project(), &project_before);
    assert_eq!(engine.revision(), revision_before);
    assert_eq!(engine.undo_depth(), undo_depth_before);
    assert_eq!(engine.redo_depth(), redo_depth_before);
    assert_eq!(engine.undo_label().map(str::to_owned), undo_label_before);
    assert_eq!(engine.redo_label().map(str::to_owned), redo_label_before);
    assert!(
        engine
            .project()
            .find_track(&TrackId::from("never"))
            .is_none()
    );
    assert!(Arc::ptr_eq(&snapshot_before, &engine.snapshot()));
    assert!(events.try_recv().is_err());
}

#[test]
fn transaction_validation_errors_leave_state_and_redo_untouched() {
    let mut engine = history_with_redo();
    let events = engine.subscribe();
    let project_before = engine.project().clone();
    let revision_before = engine.revision();
    let snapshot_before = engine.snapshot();

    let error = expect_err(engine.apply(Transaction::new(
        "   ",
        EditSource::Human,
        vec![EditCommand::AddTrack {
            track: track("x", TrackKind::Video),
        }],
    )));
    assert!(matches!(error, CoreError::EmptyLabel));
    let error = expect_err(engine.apply(Transaction::new("empty", EditSource::Agent, vec![])));
    assert!(matches!(error, CoreError::EmptyCommands));
    assert_eq!(engine.project(), &project_before);
    assert_eq!(engine.revision(), revision_before);
    assert!(Arc::ptr_eq(&snapshot_before, &engine.snapshot()));
    assert!(events.try_recv().is_err());

    apply(
        &mut engine,
        "valid after failure",
        vec![set_prop(PropertyChange::Opacity {
            clip_id: ClipId::from("c1"),
            value: 0.9,
        })],
    );
    assert_eq!(engine.revision(), revision_before + 1);
    assert_eq!(engine.redo_depth(), 0);
    assert!(!engine.can_redo());
    assert!(matches!(
        events.try_recv().unwrap().event,
        ProjectEvent::TransactionApplied { .. }
    ));
}

fn engine_at_revision_five() -> ProjectEngine {
    let mut engine = engine_with(vec![EditCommand::AddTrack {
        track: track("t1", TrackKind::Video),
    }]);
    apply(
        &mut engine,
        "add second track",
        vec![EditCommand::AddTrack {
            track: track("t2", TrackKind::Video),
        }],
    );
    assert!(engine.undo().is_ok());
    assert!(engine.redo().is_ok());
    assert!(engine.undo().is_ok());

    engine
}

fn engine_at_revision_six() -> ProjectEngine {
    let mut engine = engine_at_revision_five();
    apply(
        &mut engine,
        "add third track",
        vec![EditCommand::AddTrack {
            track: track("t3", TrackKind::Video),
        }],
    );

    engine
}

fn engine_at_revision_eight() -> ProjectEngine {
    let mut engine = engine_at_revision_six();
    apply(
        &mut engine,
        "add temp",
        vec![EditCommand::AddTrack {
            track: track("temp-track", TrackKind::Video),
        }],
    );
    apply(
        &mut engine,
        "remove temp",
        vec![EditCommand::RemoveTrack {
            track_id: TrackId::from("temp-track"),
        }],
    );

    engine
}

#[test]
fn initial_engine_state_and_undo_redo_errors() {
    let mut engine = ProjectEngine::new(Project::new(canvas())).unwrap();
    assert_eq!(engine.revision(), 0);
    assert_eq!(engine.snapshot().revision(), 0);
    assert_eq!(engine.snapshot().project(), engine.project());
    assert!(!engine.can_undo());
    assert!(!engine.can_redo());
    assert_eq!(engine.undo_label(), None);
    assert_eq!(engine.redo_label(), None);
    assert!(matches!(engine.undo(), Err(CoreError::NothingToUndo)));
    assert!(matches!(engine.redo(), Err(CoreError::NothingToRedo)));
    let initial_snapshot = engine.snapshot();
    assert_eq!(initial_snapshot.revision(), 0);
    assert!(initial_snapshot.timeline.tracks.is_empty());
}

#[test]
fn first_apply_emits_transaction_applied_event() {
    let mut engine = ProjectEngine::new(Project::new(canvas())).unwrap();
    let events = engine.subscribe();
    let events2 = engine.subscribe();
    let dropped = engine.subscribe();
    drop(dropped);
    let outcome1 = engine
        .apply(Transaction::new(
            "add track",
            EditSource::Agent,
            vec![EditCommand::AddTrack {
                track: track("t1", TrackKind::Video),
            }],
        ))
        .unwrap();

    assert_eq!(outcome1.revision, 1);
    assert_eq!(engine.revision(), 1);
    match &outcome1.event {
        ProjectEvent::TransactionApplied {
            revision,
            label,
            source,
            changed_entities,
        } => {
            assert_eq!(*revision, 1);
            assert_eq!(label, "add track");
            assert_eq!(*source, EditSource::Agent);
            assert_eq!(changed_entities.tracks, vec![TrackId::from("t1")]);
            assert!(changed_entities.clips.is_empty());
        }
        other => panic!("unexpected event: {other:?}"),
    }
    let note1 = events.try_recv().unwrap();
    assert_eq!(note1.event, outcome1.event);
    assert_eq!(note1.snapshot.revision(), 1);
    assert_eq!(note1.snapshot.project(), engine.project());
    assert_eq!(events2.try_recv().unwrap().event, outcome1.event);
    assert_eq!(engine.undo_label(), Some("add track"));
    assert_eq!(engine.redo_label(), None);
}

#[test]
fn undo_emits_event_labels_and_notifications() {
    let mut engine = ProjectEngine::new(Project::new(canvas())).unwrap();
    assert!(
        engine
            .apply(Transaction::new(
                "add track",
                EditSource::Agent,
                vec![EditCommand::AddTrack {
                    track: track("t1", TrackKind::Video),
                }],
            ))
            .is_ok()
    );
    let events = engine.subscribe();
    let events2 = engine.subscribe();
    let outcome2 = apply(
        &mut engine,
        "add second track",
        vec![EditCommand::AddTrack {
            track: track("t2", TrackKind::Video),
        }],
    );
    assert_eq!(outcome2.revision, 2);
    assert_eq!(events.try_recv().unwrap().event, outcome2.event);
    assert_eq!(events2.try_recv().unwrap().event, outcome2.event);

    let undone = engine.undo().unwrap();
    assert_eq!(undone.revision, 3);
    match &undone.event {
        ProjectEvent::Undone {
            revision,
            label,
            source,
            ..
        } => {
            assert_eq!(*revision, 3);
            assert_eq!(label, "add second track");
            assert_eq!(*source, EditSource::Human);
        }
        other => panic!("unexpected event: {other:?}"),
    }
    assert_eq!(events.try_recv().unwrap().event, undone.event);
    assert_eq!(events2.try_recv().unwrap().event, undone.event);
    assert_eq!(engine.redo_label(), Some("add second track"));
    assert_eq!(engine.undo_label(), Some("add track"));
}

#[test]
fn redo_emits_event_and_notifies_subscribers() {
    let mut engine = engine_with(vec![EditCommand::AddTrack {
        track: track("t1", TrackKind::Video),
    }]);
    apply(
        &mut engine,
        "add second track",
        vec![EditCommand::AddTrack {
            track: track("t2", TrackKind::Video),
        }],
    );
    assert!(engine.undo().is_ok());
    let events = engine.subscribe();
    let events2 = engine.subscribe();

    let redone = engine.redo().unwrap();
    assert_eq!(redone.revision, 4);
    assert!(matches!(
        &redone.event,
        ProjectEvent::Redone {
            revision: 4,
            label,
            ..
        } if label == "add second track"
    ));
    assert_eq!(events.try_recv().unwrap().event, redone.event);
    assert_eq!(events2.try_recv().unwrap().event, redone.event);
}

#[test]
fn new_apply_after_undo_clears_redo_stack_and_emits_event() {
    let mut engine = engine_at_revision_five();
    let events = engine.subscribe();
    let events2 = engine.subscribe();
    assert!(engine.can_redo());

    let outcome3 = apply(
        &mut engine,
        "add third track",
        vec![EditCommand::AddTrack {
            track: track("t3", TrackKind::Video),
        }],
    );
    assert_eq!(outcome3.revision, 6);
    assert!(!engine.can_redo());
    assert_eq!(engine.redo_depth(), 0);
    assert_eq!(engine.redo_label(), None);
    assert!(matches!(engine.redo(), Err(CoreError::NothingToRedo)));
    assert_eq!(events.try_recv().unwrap().event, outcome3.event);
    assert_eq!(events2.try_recv().unwrap().event, outcome3.event);
    assert_eq!(
        track_ids(&engine),
        vec![TrackId::from("t1"), TrackId::from("t3")]
    );
}

#[test]
fn temp_track_add_remove_and_duplicate_after_revision_six() {
    let mut engine = engine_at_revision_six();
    let events = engine.subscribe();
    let events2 = engine.subscribe();
    assert_eq!(
        track_ids(&engine),
        vec![TrackId::from("t1"), TrackId::from("t3")]
    );

    let temp_added = apply(
        &mut engine,
        "add temp",
        vec![EditCommand::AddTrack {
            track: track("temp-track", TrackKind::Video),
        }],
    );
    assert_eq!(temp_added.revision, 7);
    assert_eq!(events.try_recv().unwrap().event, temp_added.event);
    assert_eq!(events2.try_recv().unwrap().event, temp_added.event);
    let temp_removed = apply(
        &mut engine,
        "remove temp",
        vec![EditCommand::RemoveTrack {
            track_id: TrackId::from("temp-track"),
        }],
    );
    assert_eq!(temp_removed.revision, 8);
    assert_eq!(events.try_recv().unwrap().event, temp_removed.event);
    assert_eq!(events2.try_recv().unwrap().event, temp_removed.event);
    let error = apply_err(
        &mut engine,
        vec![EditCommand::AddTrack {
            track: track("temp-track", TrackKind::Video),
        }],
    );
    assert!(matches!(
        error,
        CoreError::DuplicateId { kind: "track", .. }
    ));
    assert_eq!(engine.revision(), 8);
}

#[test]
fn load_project_replaces_state_resets_history_and_emits_notice() {
    let mut engine = engine_at_revision_eight();
    let events = engine.subscribe();
    let events2 = engine.subscribe();
    let mut replacement = Project::new(CanvasSettings {
        width: 1280,
        height: 720,
        ..canvas()
    });
    replacement.metadata.name = "Loaded".to_owned();
    replacement.push_track(track("loaded-track", TrackKind::Video));

    let snapshot = engine.load_project(replacement.clone()).unwrap();
    assert_eq!(snapshot.revision(), 9);
    assert_eq!(engine.revision(), 9);
    assert_eq!(engine.project(), &replacement);
    assert_eq!(engine.undo_depth(), 0);
    assert_eq!(engine.redo_depth(), 0);
    assert!(!engine.can_undo());
    assert!(!engine.can_redo());
    assert_eq!(snapshot.project(), &replacement);
    let loaded_notice = events.try_recv().unwrap();
    assert_eq!(
        loaded_notice.event,
        ProjectEvent::ProjectLoaded { revision: 9 }
    );
    assert_eq!(loaded_notice.snapshot.revision(), 9);
    assert_eq!(loaded_notice.snapshot.project(), &replacement);
    assert_eq!(
        events2.try_recv().unwrap().event,
        ProjectEvent::ProjectLoaded { revision: 9 }
    );

    let mut invalid = replacement.clone();
    invalid.canvas.width = 641;
    assert!(matches!(
        engine.load_project(invalid),
        Err(CoreError::Validation(_))
    ));
    assert_eq!(engine.revision(), 9);
    assert_eq!(engine.project(), &replacement);
    assert!(events.try_recv().is_err());
    assert!(events2.try_recv().is_err());
    let after_load = apply(
        &mut engine,
        "add temp after load",
        vec![EditCommand::AddTrack {
            track: track("temp-track", TrackKind::Video),
        }],
    );
    assert_eq!(after_load.revision, 10);
    assert!(
        engine
            .project()
            .find_track(&TrackId::from("temp-track"))
            .is_some()
    );
    assert_eq!(events.try_recv().unwrap().event, after_load.event);
    assert_eq!(events2.try_recv().unwrap().event, after_load.event);
}

fn retired_ids_engine() -> ProjectEngine {
    engine_with(vec![
        EditCommand::AddAsset {
            asset: video_asset("v1", 10_000_000),
        },
        EditCommand::AddAsset {
            asset: video_asset("v2", 10_000_000),
        },
        EditCommand::AddTrack {
            track: track("t1", TrackKind::Video),
        },
        EditCommand::AddTrack {
            track: track("t2", TrackKind::Video),
        },
        add_clip("t1", media_clip("c1", "v1", 0, 0, 1_000_000)),
        add_clip("t2", media_clip("c2", "v2", 0, 0, 1_000_000)),
        EditCommand::AddEffect {
            clip_id: ClipId::from("c1"),
            effect: blur_effect("fx1"),
            index: None,
        },
    ])
}

#[test]
fn retired_effect_id_blocks_reuse_across_clips_and_effects() {
    let mut engine = retired_ids_engine();

    apply(
        &mut engine,
        "remove effect",
        vec![EditCommand::RemoveEffect {
            clip_id: ClipId::from("c1"),
            effect_id: EffectId::from("fx1"),
        }],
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
    engine.undo().unwrap();
    assert_eq!(effect_ids(&engine, "c1"), vec![EffectId::from("fx1")]);
    engine.redo().unwrap();
    let error = apply_err(
        &mut engine,
        vec![EditCommand::AddEffect {
            clip_id: ClipId::from("c1"),
            effect: blur_effect("fx1"),
            index: None,
        }],
    );
    assert!(matches!(
        error,
        CoreError::DuplicateId { kind: "effect", .. }
    ));
    let mut new_clip = media_clip("c3", "v2", 2_000_000, 0, 500_000);
    new_clip.effects.push(blur_effect("fx1"));
    let error = apply_err(&mut engine, vec![add_clip("t2", new_clip)]);
    assert!(matches!(
        error,
        CoreError::DuplicateId { kind: "effect", .. }
    ));
    engine.undo().unwrap();
    assert_eq!(effect_ids(&engine, "c1"), vec![EffectId::from("fx1")]);
}

#[test]
fn retired_track_id_blocks_readd_and_undo_restores_contents() {
    let mut engine = retired_ids_engine();

    apply(
        &mut engine,
        "remove track t1",
        vec![EditCommand::RemoveTrack {
            track_id: TrackId::from("t1"),
        }],
    );
    assert!(engine.project().find_track(&TrackId::from("t1")).is_none());
    assert!(engine.project().find_clip(&ClipId::from("c1")).is_none());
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
        vec![add_clip(
            "t2",
            media_clip("c1", "v2", 3_000_000, 0, 500_000),
        )],
    );
    assert!(matches!(error, CoreError::DuplicateId { kind: "clip", .. }));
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
    engine.undo().unwrap();
    assert_eq!(
        track_ids(&engine),
        vec![TrackId::from("t1"), TrackId::from("t2")]
    );
    assert_eq!(clip_ref(&engine, "c1").effects.len(), 1);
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
    engine.redo().unwrap();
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
}

#[test]
fn retired_clip_id_blocks_readd_after_clip_removal() {
    let mut engine = retired_ids_engine();

    apply(&mut engine, "remove clip c1", vec![remove_clip("c1")]);
    let error = apply_err(
        &mut engine,
        vec![add_clip(
            "t2",
            media_clip("c1", "v2", 3_000_000, 0, 500_000),
        )],
    );
    assert!(matches!(error, CoreError::DuplicateId { kind: "clip", .. }));
    engine.undo().unwrap();
    assert!(engine.project().find_clip(&ClipId::from("c1")).is_some());
    engine.redo().unwrap();
}

#[test]
fn retired_asset_id_blocks_readd_and_temp_clip_ids_regenerate() {
    let mut engine = retired_ids_engine();
    apply(&mut engine, "remove clip c1", vec![remove_clip("c1")]);

    apply(
        &mut engine,
        "remove asset v1",
        vec![EditCommand::RemoveAsset {
            asset_id: AssetId::from("v1"),
        }],
    );
    assert!(!engine.project().assets.contains_key(&AssetId::from("v1")));
    let error = apply_err(
        &mut engine,
        vec![EditCommand::AddAsset {
            asset: video_asset("v1", 10_000_000),
        }],
    );
    assert!(matches!(
        error,
        CoreError::DuplicateId { kind: "asset", .. }
    ));
    engine.undo().unwrap();
    assert_eq!(
        engine
            .project()
            .assets
            .get(&AssetId::from("v1"))
            .unwrap()
            .status,
        AssetStatus::Online
    );
    let error = apply_err(
        &mut engine,
        vec![EditCommand::AddAsset {
            asset: video_asset("v1", 10_000_000),
        }],
    );
    assert!(matches!(
        error,
        CoreError::DuplicateId { kind: "asset", .. }
    ));
    engine.redo().unwrap();
    let error = apply_err(
        &mut engine,
        vec![EditCommand::AddAsset {
            asset: video_asset("v1", 10_000_000),
        }],
    );
    assert!(matches!(
        error,
        CoreError::DuplicateId { kind: "asset", .. }
    ));

    apply(
        &mut engine,
        "add temp clip",
        vec![add_clip(
            "t2",
            media_clip("temp", "v2", 5_000_000, 0, 500_000),
        )],
    );
    engine.undo().unwrap();
    apply(
        &mut engine,
        "re-add temp clip after undo",
        vec![add_clip(
            "t2",
            media_clip("temp", "v2", 5_000_000, 0, 500_000),
        )],
    );
    assert!(engine.project().find_clip(&ClipId::from("temp")).is_some());
}
