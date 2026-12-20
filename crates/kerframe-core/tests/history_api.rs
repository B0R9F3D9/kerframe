//! History API contract: chronological entries, current/redo states, jump snapshot transfer,
//! revision/event semantics, bounds errors and interaction with transactions.

use std::sync::Arc;

use kerframe_core::{
    ApplyOutcome, Asset, AssetId, AssetKind, AssetMetadata, CanvasSettings, ChangedEntities,
    ColorSpace, CoreError, EditCommand, EditSource, HistoryEntry, HistoryState, MAX_UNDO_STEPS,
    Project, ProjectEngine, ProjectEvent, PropertyChange, Rational, Track, TrackId, TrackKind,
    Transaction,
};

fn canvas() -> CanvasSettings {
    CanvasSettings {
        width: 640,
        height: 360,
        fps: Rational::new(30, 1),
        sample_rate: 48_000,
        color_space: ColorSpace::Bt709,
    }
}

fn tx(label: &str, source: EditSource, commands: Vec<EditCommand>) -> Transaction {
    Transaction::new(label, source, commands)
}

#[expect(
    clippy::unwrap_used,
    reason = "test helper is only called from #[test] functions"
)]
fn apply(
    engine: &mut ProjectEngine,
    label: &str,
    source: EditSource,
    commands: Vec<EditCommand>,
) -> ApplyOutcome {
    engine.apply(tx(label, source, commands)).unwrap()
}

fn add_track(id: &str) -> EditCommand {
    EditCommand::AddTrack {
        track: Track::new(TrackId::from(id), TrackKind::Video, id),
    }
}

fn add_asset(id: &str) -> EditCommand {
    EditCommand::AddAsset {
        asset: Asset::new(
            AssetId::from(id),
            AssetKind::Video,
            format!("{id}.mp4"),
            format!("/media/{id}.mp4"),
            AssetMetadata {
                duration_us: 10_000_000,
                width: 640,
                height: 360,
                ..AssetMetadata::default()
            },
        ),
    }
}

fn set_work_area(start: i64, end: i64) -> EditCommand {
    EditCommand::SetWorkArea {
        range: Some((start, end)),
    }
}

fn states(entries: &[HistoryEntry]) -> Vec<HistoryState> {
    entries.iter().map(|entry| entry.state).collect()
}

fn labels(entries: &[HistoryEntry]) -> Vec<&str> {
    entries.iter().map(|entry| entry.label.as_str()).collect()
}

fn assert_tracks(entities: &ChangedEntities, expected: &[&str]) {
    let tracks: Vec<TrackId> = expected.iter().map(|id| TrackId::from(*id)).collect();
    assert_eq!(entities.tracks, tracks);
}

#[test]
fn history_entries_are_chronological_with_exact_metadata_and_states() {
    let mut engine = ProjectEngine::new(Project::new(canvas())).unwrap();
    let initial = engine.project().clone();
    assert!(engine.history_entries().is_empty());

    let t1 = apply(
        &mut engine,
        "add first track",
        EditSource::Human,
        vec![add_track("t1")],
    );
    assert_eq!(t1.revision, 1);
    let s1 = engine.project().clone();

    let t2 = apply(
        &mut engine,
        "agent imports asset",
        EditSource::Agent,
        vec![add_asset("v1")],
    );
    assert_eq!(t2.revision, 2);
    let s2 = engine.project().clone();

    let t3 = apply(
        &mut engine,
        "set work area",
        EditSource::Human,
        vec![set_work_area(0, 1_000_000)],
    );
    assert_eq!(t3.revision, 3);
    let s3 = engine.project().clone();
    assert_ne!(initial, s1);
    assert_ne!(s1, s2);
    assert_ne!(s2, s3);

    let entries = engine.history_entries();
    assert_eq!(
        labels(&entries),
        ["add first track", "agent imports asset", "set work area"]
    );
    assert_eq!(
        states(&entries),
        [
            HistoryState::Applied,
            HistoryState::Applied,
            HistoryState::Current,
        ]
    );
    for (position, entry) in entries.iter().enumerate() {
        assert_eq!(entry.index, position);
    }
    assert_eq!(entries[0].source, EditSource::Human);
    assert_eq!(entries[0].revision, 1);
    assert_tracks(&entries[0].changed_entities, &["t1"]);
    assert!(!entries[0].changed_entities.work_area_changed);
    assert!(entries[0].changed_entities.assets.is_empty());

    assert_eq!(entries[1].source, EditSource::Agent);
    assert_eq!(entries[1].revision, 2);
    assert_eq!(entries[1].changed_entities.assets, [AssetId::from("v1")]);
    assert!(entries[1].changed_entities.tracks.is_empty());

    assert_eq!(entries[2].source, EditSource::Human);
    assert_eq!(entries[2].revision, 3);
    assert!(entries[2].changed_entities.work_area_changed);
    assert!(entries[2].changed_entities.tracks.is_empty());

    // Undo moves the top applied step to the redoable tail without changing metadata order.
    let undone = engine.undo().unwrap();
    assert_eq!(undone.revision, 4);
    assert_eq!(engine.project(), &s2);
    let entries = engine.history_entries();
    assert_eq!(
        labels(&entries),
        ["add first track", "agent imports asset", "set work area"]
    );
    assert_eq!(
        states(&entries),
        [
            HistoryState::Applied,
            HistoryState::Current,
            HistoryState::Redoable,
        ]
    );
    assert_eq!(entries[2].revision, 3);
    assert_eq!(entries[2].source, EditSource::Human);
    assert!(entries[2].changed_entities.work_area_changed);

    let redone = engine.redo().unwrap();
    assert_eq!(redone.revision, 5);
    assert_eq!(engine.project(), &s3);
    let entries = engine.history_entries();
    assert_eq!(
        states(&entries),
        [
            HistoryState::Applied,
            HistoryState::Applied,
            HistoryState::Current,
        ]
    );

    // Undo twice and redo once: chronological future order must be T2 then T3.
    engine.undo().unwrap();
    engine.undo().unwrap();
    assert_eq!(engine.project(), &s1);
    let entries = engine.history_entries();
    assert_eq!(
        labels(&entries),
        ["add first track", "agent imports asset", "set work area"]
    );
    assert_eq!(
        states(&entries),
        [
            HistoryState::Current,
            HistoryState::Redoable,
            HistoryState::Redoable,
        ]
    );
    engine.redo().unwrap();
    assert_eq!(engine.project(), &s2);
    let entries = engine.history_entries();
    assert_eq!(
        states(&entries),
        [
            HistoryState::Applied,
            HistoryState::Current,
            HistoryState::Redoable,
        ]
    );
}

#[test]
fn jump_backward_and_forward_transfers_snapshots_with_one_revision_and_event() {
    let mut engine = ProjectEngine::new(Project::new(canvas())).unwrap();
    let s0 = engine.project().clone();
    apply(
        &mut engine,
        "step one",
        EditSource::Human,
        vec![add_track("t1")],
    );
    let s1 = engine.project().clone();
    apply(
        &mut engine,
        "step two",
        EditSource::Agent,
        vec![add_asset("v1")],
    );
    let s2 = engine.project().clone();
    apply(
        &mut engine,
        "step three",
        EditSource::Human,
        vec![set_work_area(0, 2_000_000)],
    );
    let s3 = engine.project().clone();
    let events = engine.subscribe();
    let before_snapshot = engine.snapshot();

    // Jump back to the first step: state after step one, steps two/three move to Redo.
    let revision = engine.jump_to_history(0).unwrap();
    assert_eq!(revision, 4);
    assert_eq!(engine.revision(), 4);
    assert_eq!(engine.project(), &s1);
    assert_eq!(engine.undo_depth(), 1);
    assert_eq!(engine.redo_depth(), 2);
    assert_eq!(engine.undo_label(), Some("step one"));
    assert_eq!(engine.redo_label(), Some("step two"));
    assert!(!Arc::ptr_eq(&before_snapshot, &engine.snapshot()));
    let entries = engine.history_entries();
    assert_eq!(
        states(&entries),
        [
            HistoryState::Current,
            HistoryState::Redoable,
            HistoryState::Redoable,
        ]
    );
    assert_eq!(labels(&entries), ["step one", "step two", "step three"]);
    let notification = events.try_recv().unwrap();
    assert_eq!(
        notification.event,
        ProjectEvent::HistoryJumped {
            revision: 4,
            from_index: Some(2),
            to_index: 0,
            label: "step one".to_owned(),
            source: EditSource::Human,
        }
    );
    assert_eq!(notification.event.revision(), 4);
    assert_eq!(notification.snapshot.revision(), 4);
    assert_eq!(notification.snapshot.project(), &s1);
    assert!(events.try_recv().is_err());

    // Jump forward to the last step: state after step three, Redo becomes empty.
    let revision = engine.jump_to_history(2).unwrap();
    assert_eq!(revision, 5);
    assert_eq!(engine.project(), &s3);
    assert_eq!(engine.undo_depth(), 3);
    assert_eq!(engine.redo_depth(), 0);
    assert_eq!(
        states(&engine.history_entries()),
        [
            HistoryState::Applied,
            HistoryState::Applied,
            HistoryState::Current,
        ]
    );
    let notification = events.try_recv().unwrap();
    assert_eq!(
        notification.event,
        ProjectEvent::HistoryJumped {
            revision: 5,
            from_index: Some(0),
            to_index: 2,
            label: "step three".to_owned(),
            source: EditSource::Human,
        }
    );
    assert_eq!(notification.snapshot.project(), &s3);
    assert!(events.try_recv().is_err());

    // Jump to a middle step with both directions still available.
    let revision = engine.jump_to_history(1).unwrap();
    assert_eq!(revision, 6);
    assert_eq!(engine.project(), &s2);
    assert_eq!(engine.undo_depth(), 2);
    assert_eq!(engine.redo_depth(), 1);
    assert_eq!(
        states(&engine.history_entries()),
        [
            HistoryState::Applied,
            HistoryState::Current,
            HistoryState::Redoable,
        ]
    );
    let notification = events.try_recv().unwrap();
    assert_eq!(
        notification.event,
        ProjectEvent::HistoryJumped {
            revision: 6,
            from_index: Some(2),
            to_index: 1,
            label: "step two".to_owned(),
            source: EditSource::Agent,
        }
    );
    assert_eq!(notification.snapshot.project(), &s2);
    assert!(events.try_recv().is_err());

    // Jump from the middle to zero and back to the end again.
    engine.jump_to_history(0).unwrap();
    assert_eq!(engine.project(), &s1);
    let notification = events.try_recv().unwrap();
    match notification.event {
        ProjectEvent::HistoryJumped {
            revision,
            from_index,
            to_index,
            label,
            source,
        } => {
            assert_eq!(revision, 7);
            assert_eq!(from_index, Some(1));
            assert_eq!(to_index, 0);
            assert_eq!(label, "step one");
            assert_eq!(source, EditSource::Human);
        }
        other => panic!("unexpected event: {other:?}"),
    }
    engine.jump_to_history(2).unwrap();
    assert_eq!(engine.project(), &s3);
    assert_eq!(engine.undo_depth(), 3);
    assert_eq!(engine.redo_depth(), 0);
    assert!(events.try_recv().is_ok());
    assert!(events.try_recv().is_err());

    // Jumping to the current step is still a successful jump: one revision, one event.
    let entries_before = engine.history_entries();
    let revision = engine.jump_to_history(2).unwrap();
    assert_eq!(revision, 9);
    assert_eq!(engine.project(), &s3);
    assert_eq!(engine.history_entries(), entries_before);
    let notification = events.try_recv().unwrap();
    assert_eq!(
        notification.event,
        ProjectEvent::HistoryJumped {
            revision: 9,
            from_index: Some(2),
            to_index: 2,
            label: "step three".to_owned(),
            source: EditSource::Human,
        }
    );
    assert!(events.try_recv().is_err());

    // The initial snapshot is not a history entry; jumping from the undone baseline forward works.
    engine.undo().unwrap();
    engine.undo().unwrap();
    engine.undo().unwrap();
    for _ in 0..3 {
        assert!(events.try_recv().is_ok());
    }
    assert_eq!(engine.project(), &s0);
    assert_eq!(engine.undo_depth(), 0);
    assert_eq!(engine.redo_depth(), 3);
    let entries = engine.history_entries();
    assert_eq!(
        states(&entries),
        [
            HistoryState::Redoable,
            HistoryState::Redoable,
            HistoryState::Redoable,
        ]
    );
    assert_eq!(labels(&entries), ["step one", "step two", "step three"]);
    let revision = engine.jump_to_history(1).unwrap();
    assert_eq!(revision, engine.revision());
    assert_eq!(engine.project(), &s2);
    assert_eq!(engine.undo_depth(), 2);
    assert_eq!(engine.redo_depth(), 1);
    assert_eq!(
        states(&engine.history_entries()),
        [
            HistoryState::Applied,
            HistoryState::Current,
            HistoryState::Redoable,
        ]
    );
    let notification = events.try_recv().unwrap();
    assert_eq!(
        notification.event,
        ProjectEvent::HistoryJumped {
            revision,
            from_index: None,
            to_index: 1,
            label: "step two".to_owned(),
            source: EditSource::Agent,
        }
    );
    assert!(events.try_recv().is_err());
}

#[test]
fn jump_from_fully_undone_history_and_from_current_zero_publish_distinct_events() {
    let mut engine = ProjectEngine::new(Project::new(canvas())).unwrap();
    let s0 = engine.project().clone();
    apply(
        &mut engine,
        "step one",
        EditSource::Human,
        vec![add_track("t1")],
    );
    let s1 = engine.project().clone();
    apply(
        &mut engine,
        "step two",
        EditSource::Agent,
        vec![add_asset("v1")],
    );
    let events = engine.subscribe();
    engine.undo().unwrap();
    engine.undo().unwrap();
    assert!(events.try_recv().is_ok());
    assert!(events.try_recv().is_ok());
    assert_eq!(engine.project(), &s0);
    assert_eq!(engine.undo_depth(), 0);
    assert_eq!(engine.redo_depth(), 2);
    let revision_before = engine.revision();

    let revision_from_none = engine.jump_to_history(0).unwrap();
    assert_eq!(revision_from_none, revision_before + 1);
    assert_eq!(engine.project(), &s1);
    assert_eq!(engine.undo_depth(), 1);
    assert_eq!(engine.redo_depth(), 1);
    let first = events.try_recv().unwrap();
    assert_eq!(
        first.event,
        ProjectEvent::HistoryJumped {
            revision: revision_from_none,
            from_index: None,
            to_index: 0,
            label: "step one".to_owned(),
            source: EditSource::Human,
        }
    );
    assert_eq!(first.event.revision(), revision_from_none);
    assert_eq!(first.snapshot.revision(), revision_from_none);
    assert_eq!(first.snapshot.project(), &s1);
    assert!(events.try_recv().is_err());

    let revision_from_zero = engine.jump_to_history(0).unwrap();
    assert_eq!(revision_from_zero, revision_from_none + 1);
    assert_eq!(engine.project(), &s1);
    assert_eq!(engine.undo_depth(), 1);
    assert_eq!(engine.redo_depth(), 1);
    let second = events.try_recv().unwrap();
    assert_eq!(
        second.event,
        ProjectEvent::HistoryJumped {
            revision: revision_from_zero,
            from_index: Some(0),
            to_index: 0,
            label: "step one".to_owned(),
            source: EditSource::Human,
        }
    );
    assert_ne!(first.event, second.event);
    assert_eq!(second.event.revision(), revision_from_zero);
    assert_eq!(second.snapshot.revision(), revision_from_zero);
    assert_eq!(second.snapshot.project(), &s1);
    assert!(events.try_recv().is_err());
}

#[test]
fn jump_errors_are_typed_and_leave_state_and_subscribers_untouched() {
    let mut engine = ProjectEngine::new(Project::new(canvas())).unwrap();
    let events = engine.subscribe();
    let initial_snapshot = engine.snapshot();
    let error = engine.jump_to_history(0).unwrap_err();
    assert!(matches!(
        error,
        CoreError::HistoryIndexOutOfBounds { index: 0, len: 0 }
    ));
    assert_eq!(engine.revision(), 0);
    assert!(engine.history_entries().is_empty());
    assert!(Arc::ptr_eq(&initial_snapshot, &engine.snapshot()));
    assert!(events.try_recv().is_err());

    apply(
        &mut engine,
        "only step",
        EditSource::Human,
        vec![add_track("t1")],
    );
    assert!(events.try_recv().is_ok());
    engine.undo().unwrap();
    assert!(events.try_recv().is_ok());

    let project_before = engine.project().clone();
    let revision_before = engine.revision();
    let entries_before = engine.history_entries();
    let snapshot_before = engine.snapshot();
    for index in [1, 2, usize::MAX] {
        let error = engine.jump_to_history(index).unwrap_err();
        assert!(matches!(
            error,
            CoreError::HistoryIndexOutOfBounds { len: 1, .. }
        ));
        assert_eq!(engine.project(), &project_before);
        assert_eq!(engine.revision(), revision_before);
        assert_eq!(engine.undo_depth(), 0);
        assert_eq!(engine.redo_depth(), 1);
        assert_eq!(engine.history_entries(), entries_before);
        assert!(Arc::ptr_eq(&snapshot_before, &engine.snapshot()));
        assert!(events.try_recv().is_err());
    }

    // A failed jump does not invalidate the valid redoable step.
    assert_eq!(engine.jump_to_history(0).unwrap(), revision_before + 1);
    assert_eq!(engine.undo_depth(), 1);
    assert_eq!(engine.redo_depth(), 0);
    assert!(events.try_recv().is_ok());
    assert!(events.try_recv().is_err());

    // Loading another project clears history; jumping then reports an empty history error.
    let loaded = engine.project().clone();
    let loaded_snapshot = engine.load_project(loaded).unwrap();
    assert_eq!(loaded_snapshot.revision(), engine.revision());
    assert!(events.try_recv().is_ok());
    let revision_before = engine.revision();
    let error = engine.jump_to_history(0).unwrap_err();
    assert!(matches!(
        error,
        CoreError::HistoryIndexOutOfBounds { index: 0, len: 0 }
    ));
    assert_eq!(engine.revision(), revision_before);
    assert!(engine.history_entries().is_empty());
    assert!(events.try_recv().is_err());
}

#[test]
fn undo_redo_and_new_transactions_work_after_jump() {
    let mut engine = ProjectEngine::new(Project::new(canvas())).unwrap();
    apply(&mut engine, "t1", EditSource::Human, vec![add_track("t1")]);
    let s1 = engine.project().clone();
    apply(&mut engine, "t2", EditSource::Agent, vec![add_asset("v1")]);
    let s2 = engine.project().clone();
    apply(
        &mut engine,
        "t3",
        EditSource::Human,
        vec![set_work_area(0, 3_000_000)],
    );
    let s3 = engine.project().clone();

    // Jump one step back, then undo/redo operate on the transferred snapshots.
    engine.jump_to_history(1).unwrap();
    assert_eq!(engine.project(), &s2);
    let undone = engine.undo().unwrap();
    assert_eq!(engine.project(), &s1);
    assert!(matches!(
        undone.event,
        ProjectEvent::Undone {
            ref label,
            source: EditSource::Agent,
            ..
        } if label == "t2"
    ));
    assert_eq!(engine.undo_depth(), 1);
    assert_eq!(engine.redo_depth(), 2);
    let redone = engine.redo().unwrap();
    assert_eq!(engine.project(), &s2);
    assert!(matches!(
        redone.event,
        ProjectEvent::Redone {
            ref label,
            source: EditSource::Agent,
            ..
        } if label == "t2"
    ));
    let redone = engine.redo().unwrap();
    assert_eq!(engine.project(), &s3);
    assert!(matches!(
        redone.event,
        ProjectEvent::Redone { ref label, .. } if label == "t3"
    ));

    // Jump back to the first step and apply a new transaction: Redo is cleared, Undo keeps t1.
    engine.jump_to_history(0).unwrap();
    assert_eq!(engine.project(), &s1);
    assert_eq!(engine.redo_depth(), 2);
    let revision_before = engine.revision();
    let outcome = apply(
        &mut engine,
        "after jump",
        EditSource::Agent,
        vec![add_track("t2")],
    );
    assert_eq!(outcome.revision, revision_before + 1);
    assert_eq!(engine.redo_depth(), 0);
    assert!(!engine.can_redo());
    assert_eq!(engine.undo_depth(), 2);
    let entries = engine.history_entries();
    assert_eq!(labels(&entries), ["t1", "after jump"]);
    assert_eq!(
        states(&entries),
        [HistoryState::Applied, HistoryState::Current]
    );
    assert_eq!(entries[1].source, EditSource::Agent);
    assert_eq!(entries[1].revision, revision_before + 1);
    assert_tracks(&entries[1].changed_entities, &["t2"]);
    assert!(engine.jump_to_history(2).is_err());

    engine.undo().unwrap();
    assert_eq!(engine.project(), &s1);
    engine.undo().unwrap();
    assert!(engine.project().timeline.tracks.is_empty());
}

#[test]
fn history_limit_truncation_and_jump_boundaries_hold() {
    let mut engine = ProjectEngine::new(Project::new(canvas())).unwrap();
    for step in 0..205_u32 {
        apply(
            &mut engine,
            &format!("step-{step}"),
            if step % 2 == 0 {
                EditSource::Human
            } else {
                EditSource::Agent
            },
            vec![set_work_area(0, i64::from(step + 1) * 1_000)],
        );
    }
    assert_eq!(engine.revision(), 205);
    let entries = engine.history_entries();
    assert_eq!(entries.len(), MAX_UNDO_STEPS);
    assert_eq!(entries[0].index, 0);
    assert_eq!(entries[0].label, "step-5");
    assert_eq!(entries[0].revision, 6);
    assert_eq!(entries[MAX_UNDO_STEPS - 1].index, MAX_UNDO_STEPS - 1);
    assert_eq!(entries[MAX_UNDO_STEPS - 1].label, "step-204");
    assert_eq!(entries[MAX_UNDO_STEPS - 1].revision, 205);
    assert_eq!(entries[MAX_UNDO_STEPS - 1].state, HistoryState::Current);
    assert!(
        entries[..MAX_UNDO_STEPS - 1]
            .iter()
            .all(|entry| entry.state == HistoryState::Applied)
    );

    assert!(engine.jump_to_history(MAX_UNDO_STEPS).is_err());
    assert_eq!(engine.jump_to_history(0).unwrap(), 206);
    assert_eq!(engine.undo_depth(), 1);
    assert_eq!(engine.redo_depth(), MAX_UNDO_STEPS - 1);
    let entries = engine.history_entries();
    assert_eq!(entries.len(), MAX_UNDO_STEPS);
    assert_eq!(entries[0].label, "step-5");
    assert_eq!(entries[0].state, HistoryState::Current);
    assert_eq!(entries[1].label, "step-6");
    assert_eq!(entries[1].state, HistoryState::Redoable);
    assert_eq!(entries[MAX_UNDO_STEPS - 1].label, "step-204");
    assert_eq!(entries[MAX_UNDO_STEPS - 1].state, HistoryState::Redoable);

    assert_eq!(engine.jump_to_history(MAX_UNDO_STEPS - 1).unwrap(), 207);
    assert_eq!(engine.undo_depth(), MAX_UNDO_STEPS);
    assert_eq!(engine.redo_depth(), 0);
    assert_eq!(engine.history_entries().len(), MAX_UNDO_STEPS);
    assert_eq!(engine.project().timeline.work_area, Some((0, 205_000)));
    for _ in 0..MAX_UNDO_STEPS {
        engine.undo().unwrap();
    }
    assert!(!engine.can_undo());
    assert_eq!(engine.history_entries().len(), MAX_UNDO_STEPS);
    assert!(
        engine
            .history_entries()
            .iter()
            .all(|entry| entry.state == HistoryState::Redoable)
    );
}

#[test]
fn repeated_property_edits_preserve_history_entries_for_coalescing_contract() {
    let mut engine = ProjectEngine::new(Project::new(canvas())).unwrap();
    apply(
        &mut engine,
        "setup track",
        EditSource::Human,
        vec![add_track("t1")],
    );
    let base = engine.project().clone();
    for (value, source, label) in [
        (true, EditSource::Human, "mute 1"),
        (false, EditSource::Human, "unmute 2"),
        (true, EditSource::Agent, "agent mute 3"),
    ] {
        apply(
            &mut engine,
            label,
            source,
            vec![EditCommand::SetProperty {
                change: PropertyChange::TrackMute {
                    track_id: TrackId::from("t1"),
                    mute: value,
                },
            }],
        );
    }

    let entries = engine.history_entries();
    assert_eq!(
        labels(&entries),
        ["setup track", "mute 1", "unmute 2", "agent mute 3"]
    );
    assert_eq!(
        states(&entries),
        [
            HistoryState::Applied,
            HistoryState::Applied,
            HistoryState::Applied,
            HistoryState::Current,
        ]
    );
    assert_eq!(entries[1].source, EditSource::Human);
    assert_eq!(entries[2].source, EditSource::Human);
    assert_eq!(entries[3].source, EditSource::Agent);
    assert_eq!(entries[1].changed_entities.tracks, [TrackId::from("t1")]);
    assert_eq!(entries[2].changed_entities.tracks, [TrackId::from("t1")]);
    assert_eq!(entries[3].changed_entities.tracks, [TrackId::from("t1")]);
    assert_eq!(entries[1].revision, 2);
    assert_eq!(entries[2].revision, 3);
    assert_eq!(entries[3].revision, 4);

    // Jump across repeated edits on the same entity/property rebases correctly both ways.
    engine.jump_to_history(1).unwrap();
    assert!(engine.project().timeline.tracks[0].mute);
    assert_eq!(engine.undo_depth(), 2);
    assert_eq!(engine.redo_depth(), 2);
    engine.jump_to_history(3).unwrap();
    assert!(engine.project().timeline.tracks[0].mute);
    assert_eq!(engine.undo_depth(), 4);
    assert_eq!(engine.redo_depth(), 0);
    engine.jump_to_history(2).unwrap();
    assert!(!engine.project().timeline.tracks[0].mute);
    assert_eq!(engine.undo_depth(), 3);
    assert_eq!(engine.redo_depth(), 1);
    engine.jump_to_history(0).unwrap();
    assert_eq!(engine.project(), &base);
}
