//! Coverage for composite transactions, `changed_entities` reporting across commands and
//! undo/redo (including `EditSource::Agent`) and failed-transaction retirement/history safety.

use super::support::*;

fn composite_setup_transaction() -> Transaction {
    Transaction::new(
        "composite setup",
        EditSource::Agent,
        vec![
            EditCommand::AddAsset {
                asset: video_asset("v2", 10_000_000),
            },
            EditCommand::AddTrack {
                track: track("t1", TrackKind::Video),
            },
            add_clip("t1", media_clip("c2", "v2", 0, 0, 4_000_000)),
            EditCommand::AddEffect {
                clip_id: ClipId::from("c2"),
                effect: blur_effect("fx2"),
                index: None,
            },
            EditCommand::SplitClip {
                clip_id: ClipId::from("c2"),
                at_us: 1_000_000,
            },
        ],
    )
}

fn applied_composite_engine() -> (ProjectEngine, Project, Project) {
    let mut engine = engine_with(vec![]);
    let before = engine.project().clone();
    assert!(engine.apply(composite_setup_transaction()).is_ok());
    let after = engine.project().clone();

    (engine, before, after)
}

#[test]
fn composite_transaction_reports_changed_entities_and_applies_effects() {
    let mut engine = engine_with(vec![]);
    let before = engine.project().clone();
    let outcome = engine.apply(composite_setup_transaction()).unwrap();

    assert_eq!(outcome.revision, 1);
    assert_eq!(outcome.snapshot.revision(), 1);
    match &outcome.event {
        ProjectEvent::TransactionApplied {
            revision,
            label,
            source,
            changed_entities,
        } => {
            assert_eq!(*revision, 1);
            assert_eq!(label, "composite setup");
            assert_eq!(*source, EditSource::Agent);
            assert_eq!(changed_entities.assets, vec![AssetId::from("v2")]);
            assert_eq!(changed_entities.tracks, vec![TrackId::from("t1")]);
            assert!(changed_entities.clips.contains(&ClipId::from("c2")));
            assert!(
                changed_entities
                    .clips
                    .contains(&ClipId::from("c2_split_1000000"))
            );
            assert!(changed_entities.effects.contains(&EffectId::from("fx2")));
            assert!(
                changed_entities
                    .effects
                    .contains(&EffectId::from("fx2__c2_split_1000000"))
            );
        }
        other => panic!("unexpected event {other:?}"),
    }
    let right = clip_ref(&engine, "c2_split_1000000").clone();
    assert_eq!(right.effects.len(), 1);
    assert_eq!(right.effects[0].id, EffectId::from("fx2__c2_split_1000000"));
    assert_ne!(engine.project(), &before);
}

#[test]
fn composite_transaction_agent_undo_redo_events_and_state() {
    let (mut engine, before, after) = applied_composite_engine();

    let undone = engine.undo().unwrap();
    assert_eq!(undone.revision, 2);
    match &undone.event {
        ProjectEvent::Undone {
            revision,
            label,
            source,
            changed_entities,
        } => {
            assert_eq!(*revision, 2);
            assert_eq!(label, "composite setup");
            assert_eq!(*source, EditSource::Agent);
            assert!(changed_entities.assets.contains(&AssetId::from("v2")));
            assert!(changed_entities.tracks.contains(&TrackId::from("t1")));
            assert!(changed_entities.clips.contains(&ClipId::from("c2")));
            assert!(
                changed_entities
                    .clips
                    .contains(&ClipId::from("c2_split_1000000"))
            );
            assert!(changed_entities.effects.contains(&EffectId::from("fx2")));
        }
        other => panic!("unexpected event {other:?}"),
    }
    assert_eq!(engine.project(), &before);
    assert!(engine.project().assets.is_empty());
    assert!(engine.project().timeline.tracks.is_empty());

    let redone = engine.redo().unwrap();
    assert_eq!(redone.revision, 3);
    match &redone.event {
        ProjectEvent::Redone {
            revision,
            label,
            source,
            changed_entities,
        } => {
            assert_eq!(*revision, 3);
            assert_eq!(label, "composite setup");
            assert_eq!(*source, EditSource::Agent);
            assert!(changed_entities.clips.contains(&ClipId::from("c2")));
            assert!(changed_entities.assets.contains(&AssetId::from("v2")));
        }
        other => panic!("unexpected event {other:?}"),
    }
    assert_eq!(engine.project(), &after);
}

fn changed_entities_engine() -> ProjectEngine {
    engine_with(vec![
        EditCommand::AddAsset {
            asset: video_asset("v1", 10_000_000),
        },
        EditCommand::AddTrack {
            track: track("t1", TrackKind::Video),
        },
        EditCommand::AddTrack {
            track: track("tsub", TrackKind::OverlayText),
        },
        add_clip("t1", media_clip("c1", "v1", 0, 0, 4_000_000)),
    ])
}

#[test]
fn changed_entities_for_split_and_trim() {
    let mut engine = changed_entities_engine();

    let outcome = apply(
        &mut engine,
        "split",
        vec![EditCommand::SplitClip {
            clip_id: ClipId::from("c1"),
            at_us: 1_000_000,
        }],
    );
    let changed = changed_of(&outcome);
    assert!(changed.clips.contains(&ClipId::from("c1")));
    assert!(changed.clips.contains(&ClipId::from("c1_split_1000000")));
    assert_eq!(changed.tracks, vec![TrackId::from("t1")]);
    assert!(changed.assets.is_empty());
    assert!(changed.effects.is_empty());
    let undone = engine.undo().unwrap();
    let changed = changed_of(&undone);
    assert!(changed.clips.contains(&ClipId::from("c1")));
    assert!(changed.clips.contains(&ClipId::from("c1_split_1000000")));
    assert_eq!(changed.tracks, vec![TrackId::from("t1")]);

    let outcome = apply(
        &mut engine,
        "trim",
        vec![trim("c1", TrimEdge::Start, 500_000)],
    );
    let changed = changed_of(&outcome);
    assert_eq!(changed.clips, vec![ClipId::from("c1")]);
    assert!(changed.tracks.is_empty());
    let undone = engine.undo().unwrap();
    assert_eq!(changed_of(&undone).clips, vec![ClipId::from("c1")]);
    assert!(changed_of(&undone).tracks.is_empty());
    let redone = engine.redo().unwrap();
    assert_eq!(changed_of(&redone).clips, vec![ClipId::from("c1")]);
    assert!(changed_of(&redone).tracks.is_empty());
    engine.undo().unwrap();
}

#[test]
fn changed_entities_for_canvas_settings() {
    let mut engine = changed_entities_engine();
    let mut canvas_1280 = canvas();
    canvas_1280.width = 1280;
    canvas_1280.height = 720;

    let outcome = apply(
        &mut engine,
        "canvas",
        vec![EditCommand::SetCanvasSettings {
            canvas: canvas_1280.clone(),
        }],
    );
    let changed = changed_of(&outcome);
    assert!(changed.assets.is_empty());
    assert!(changed.tracks.is_empty());
    assert!(changed.clips.is_empty());
    assert!(changed.effects.is_empty());
    assert_eq!(engine.project().canvas, canvas_1280);
    let undone = engine.undo().unwrap();
    let changed = changed_of(&undone);
    assert!(changed.assets.is_empty() && changed.tracks.is_empty() && changed.clips.is_empty());
    assert_eq!(engine.project().canvas, canvas());
}

#[test]
fn changed_entities_for_subtitles_and_remove_track() {
    let mut engine = changed_entities_engine();

    let outcome = apply(
        &mut engine,
        "import subtitles",
        vec![EditCommand::ImportSubtitles {
            track_id: TrackId::from("tsub"),
            clips: vec![plain_text_clip("s1", "hello", 0, 500_000)],
        }],
    );
    let changed = changed_of(&outcome);
    assert_eq!(changed.clips, vec![ClipId::from("s1")]);
    assert_eq!(changed.tracks, vec![TrackId::from("tsub")]);
    let undone = engine.undo().unwrap();
    let changed = changed_of(&undone);
    assert_eq!(changed.clips, vec![ClipId::from("s1")]);
    assert_eq!(changed.tracks, vec![TrackId::from("tsub")]);
    assert!(engine.project().find_clip(&ClipId::from("s1")).is_none());
    let redone = engine.redo().unwrap();
    assert_eq!(changed_of(&redone).clips, vec![ClipId::from("s1")]);

    let outcome = apply(
        &mut engine,
        "remove track with clips",
        vec![EditCommand::RemoveTrack {
            track_id: TrackId::from("tsub"),
        }],
    );
    let changed = changed_of(&outcome);
    assert_eq!(changed.tracks, vec![TrackId::from("tsub")]);
    assert_eq!(changed.clips, vec![ClipId::from("s1")]);
    assert_eq!(engine.project().timeline.tracks.len(), 1);
    let undone = engine.undo().unwrap();
    let changed = changed_of(&undone);
    assert_eq!(changed.tracks, vec![TrackId::from("tsub")]);
    assert_eq!(changed.clips, vec![ClipId::from("s1")]);
    assert_eq!(
        engine
            .project()
            .find_clip(&ClipId::from("s1"))
            .unwrap()
            .0
            .id,
        TrackId::from("tsub")
    );
    let redone = engine.redo().unwrap();
    let changed = changed_of(&redone);
    assert_eq!(changed.tracks, vec![TrackId::from("tsub")]);
    assert_eq!(changed.clips, vec![ClipId::from("s1")]);
    assert!(engine.project().find_clip(&ClipId::from("s1")).is_none());
}

#[test]
fn failed_transaction_does_not_retire_ids_or_mutate_history() {
    let mut engine = engine_with(vec![
        EditCommand::AddAsset {
            asset: video_asset("v1", 10_000_000),
        },
        EditCommand::AddTrack {
            track: track("t1", TrackKind::Video),
        },
        add_clip("t1", media_clip("c1", "v1", 0, 0, 4_000_000)),
    ]);
    let original = engine.project().clone();
    let revision = engine.revision();
    let undo_depth = engine.undo_depth();
    let redo_depth = engine.redo_depth();

    // Inside one failing transaction create, remove and then fail after all four temporary IDs
    // have been deleted. A correct engine never mutates its retired set before commit.
    let temp_commands = |with_failure: bool| {
        let mut commands = vec![
            EditCommand::AddAsset {
                asset: video_asset("v_tmp", 1_000_000),
            },
            EditCommand::AddTrack {
                track: track("t_tmp", TrackKind::Video),
            },
            add_clip("t_tmp", media_clip("c_tmp", "v_tmp", 0, 0, 500_000)),
            EditCommand::AddEffect {
                clip_id: ClipId::from("c_tmp"),
                effect: blur_effect("fx_tmp"),
                index: None,
            },
            EditCommand::RemoveEffect {
                clip_id: ClipId::from("c_tmp"),
                effect_id: EffectId::from("fx_tmp"),
            },
            remove_clip("c_tmp"),
            EditCommand::RemoveTrack {
                track_id: TrackId::from("t_tmp"),
            },
            EditCommand::RemoveAsset {
                asset_id: AssetId::from("v_tmp"),
            },
        ];
        if with_failure {
            commands.push(EditCommand::AddTrack {
                track: track("t1", TrackKind::Video),
            });
        }
        commands
    };

    let error = apply_err(&mut engine, temp_commands(true));
    assert!(
        matches!(error, CoreError::DuplicateId { kind: "track", .. }),
        "{error}"
    );
    assert_eq!(engine.project(), &original);
    assert_eq!(engine.revision(), revision);
    assert_eq!(engine.undo_depth(), undo_depth);
    assert_eq!(engine.redo_depth(), redo_depth);

    // All four IDs created-and-removed by the rolled-back transaction are free to reuse.
    let outcome = apply(
        &mut engine,
        "reuse ids after failed removal",
        vec![
            EditCommand::AddAsset {
                asset: video_asset("v_tmp", 1_000_000),
            },
            EditCommand::AddTrack {
                track: track("t_tmp", TrackKind::Video),
            },
            add_clip("t_tmp", media_clip("c_tmp", "v_tmp", 0, 0, 500_000)),
            EditCommand::AddEffect {
                clip_id: ClipId::from("c_tmp"),
                effect: blur_effect("fx_tmp"),
                index: None,
            },
        ],
    );
    let changed = changed_of(&outcome);
    assert!(changed.assets.contains(&AssetId::from("v_tmp")));
    assert!(changed.tracks.contains(&TrackId::from("t_tmp")));
    assert!(changed.clips.contains(&ClipId::from("c_tmp")));
    assert!(changed.effects.contains(&EffectId::from("fx_tmp")));
    assert_eq!(outcome.revision, revision + 1);
    engine.undo().unwrap();
    assert_eq!(engine.project(), &original);
    assert_eq!(engine.revision(), revision + 2);
    assert_eq!(engine.undo_depth(), undo_depth);
    assert_eq!(engine.redo_depth(), 1);

    // Sanity: the helper without the failing tail is valid, so the rejection above came only
    // from the duplicate track and not from an invalid setup command sequence.
    let mut control = ProjectEngine::new(Project::new(canvas())).unwrap();
    control
        .apply(Transaction::new(
            "control",
            EditSource::Human,
            temp_commands(false),
        ))
        .unwrap();
    assert!(control.project().assets.is_empty());
    assert!(control.project().timeline.tracks.is_empty());
}
