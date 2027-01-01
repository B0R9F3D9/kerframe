//! History API contract: chronological entries, current/redo states, jump snapshot transfer,
//! revision/event semantics, bounds errors and interaction with transactions.

use std::sync::Arc;

use kerframe_core::{
    ApplyOutcome, Asset, AssetId, AssetKind, AssetMetadata, CanvasSettings, ChangedEntities, Clip,
    ClipId, ColorSpace, CoreError, EditCommand, EditSource, Effect, EffectId, EffectKind,
    HistoryEntry, HistoryState, LinkGroupId, MAX_UNDO_STEPS, Project, ProjectEngine, ProjectEvent,
    PropertyChange, Rational, RippleScope, Track, TrackId, TrackKind, Transaction,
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

fn add_audio_asset(id: &str) -> EditCommand {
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
                audio_streams: vec![kerframe_core::AudioStreamInfo {
                    stream_index: 0,
                    codec: "aac".to_owned(),
                    sample_rate: 48_000,
                    channels: 2,
                    language: None,
                }],
                ..AssetMetadata::default()
            },
        ),
    }
}

fn media_clip(id: &str, asset_id: &str, timeline_start: i64, duration: i64) -> Clip {
    Clip::new_media(
        ClipId::from(id),
        AssetId::from(asset_id),
        timeline_start,
        0,
        duration,
    )
}

fn add_clip(track_id: &str, clip: Clip) -> EditCommand {
    EditCommand::AddClip {
        track_id: TrackId::from(track_id),
        clip: Box::new(clip),
    }
}

fn add_effect(clip_id: &str, effect_id: &str) -> EditCommand {
    EditCommand::AddEffect {
        clip_id: ClipId::from(clip_id),
        effect: Effect::new(EffectId::from(effect_id), EffectKind::color_grade()),
        index: None,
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

#[expect(
    clippy::unwrap_used,
    reason = "test setup helper is only called from #[test] functions"
)]
fn three_step_history() -> (ProjectEngine, [Project; 4]) {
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
    (engine, [s0, s1, s2, s3])
}

#[test]
fn history_entries_are_chronological_with_exact_metadata() {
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
}

#[test]
fn undo_and_redo_preserve_history_order_and_states() {
    let (mut engine, snapshots) = three_step_history();
    let [_, s1, s2, s3] = snapshots;

    // Undo moves the top applied step to the redoable tail without changing metadata order.
    let undone = engine.undo().unwrap();
    assert_eq!(undone.revision, 4);
    assert_eq!(engine.project(), &s2);
    let entries = engine.history_entries();
    assert_eq!(labels(&entries), ["step one", "step two", "step three"]);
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
    assert_eq!(labels(&entries), ["step one", "step two", "step three"]);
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
fn jump_backward_transfers_snapshot_and_publishes_event() {
    let (mut engine, snapshots) = three_step_history();
    let [_, s1, _, _] = snapshots;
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
}

#[test]
fn jump_forward_to_last_transfers_snapshot_and_clears_redo() {
    let (mut engine, snapshots) = three_step_history();
    let [_, _, _, s3] = snapshots;
    assert_eq!(engine.jump_to_history(0).unwrap(), 4);
    let events = engine.subscribe();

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
}

#[test]
fn jump_to_middle_keeps_both_directions_available() {
    let (mut engine, snapshots) = three_step_history();
    let [_, _, s2, _] = snapshots;
    let events = engine.subscribe();

    // Jump to a middle step with both directions still available.
    let revision = engine.jump_to_history(1).unwrap();
    assert_eq!(revision, 4);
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
            revision: 4,
            from_index: Some(2),
            to_index: 1,
            label: "step two".to_owned(),
            source: EditSource::Agent,
        }
    );
    assert_eq!(notification.snapshot.project(), &s2);
    assert!(events.try_recv().is_err());
}

#[test]
fn jump_between_middle_zero_and_end_emits_events() {
    let (mut engine, snapshots) = three_step_history();
    let [_, s1, _, s3] = snapshots;
    engine.jump_to_history(1).unwrap();
    let events = engine.subscribe();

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
            assert_eq!(revision, 5);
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
}

#[test]
fn jump_to_current_step_is_noop() {
    let (mut engine, snapshots) = three_step_history();
    let [_, _, _, s3] = snapshots;
    let events = engine.subscribe();

    // Jumping to the current step is a no-op: no revision, snapshot, event or stack change.
    let entries_before = engine.history_entries();
    let revision_before = engine.revision();
    let snapshot_before = engine.snapshot();
    let revision = engine.jump_to_history(2).unwrap();
    assert_eq!(revision, revision_before);
    assert_eq!(engine.revision(), revision_before);
    assert_eq!(engine.project(), &s3);
    assert_eq!(engine.undo_depth(), 3);
    assert_eq!(engine.redo_depth(), 0);
    assert_eq!(engine.history_entries(), entries_before);
    assert!(Arc::ptr_eq(&snapshot_before, &engine.snapshot()));
    assert!(events.try_recv().is_err());
}

#[test]
fn jump_from_undone_baseline_forward_works() {
    let (mut engine, snapshots) = three_step_history();
    let [s0, _, s2, _] = snapshots;
    engine.undo().unwrap();
    engine.undo().unwrap();
    engine.undo().unwrap();
    let events = engine.subscribe();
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

    // The initial snapshot is not a history entry; jumping from the undone baseline forward works.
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
fn jump_from_fully_undone_history_publishes_event() {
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
    assert_eq!(engine.redo_label(), Some("step two"));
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
}

#[test]
fn jump_to_current_index_after_undone_jump_is_noop() {
    let mut engine = ProjectEngine::new(Project::new(canvas())).unwrap();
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
    engine.undo().unwrap();
    engine.undo().unwrap();
    engine.jump_to_history(0).unwrap();
    let events = engine.subscribe();

    // Repeating the jump at the current index is a no-op distinct from None -> 0.
    let entries_before = engine.history_entries();
    let snapshot_before = engine.snapshot();
    let revision_before = engine.revision();
    let revision_from_current = engine.jump_to_history(0).unwrap();
    assert_eq!(revision_from_current, revision_before);
    assert_eq!(engine.project(), &s1);
    assert_eq!(engine.undo_depth(), 1);
    assert_eq!(engine.redo_depth(), 1);
    assert_eq!(engine.redo_label(), Some("step two"));
    assert_eq!(engine.history_entries(), entries_before);
    assert!(Arc::ptr_eq(&snapshot_before, &engine.snapshot()));
    assert!(events.try_recv().is_err());
}

#[test]
fn jump_on_empty_history_is_typed_and_leaves_state_untouched() {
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
}

#[test]
fn jump_out_of_bounds_after_undo_keeps_state_and_events_untouched() {
    let mut engine = ProjectEngine::new(Project::new(canvas())).unwrap();
    let events = engine.subscribe();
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
}

#[test]
fn load_project_clears_history_and_jump_reports_empty() {
    let mut engine = ProjectEngine::new(Project::new(canvas())).unwrap();
    apply(
        &mut engine,
        "only step",
        EditSource::Human,
        vec![add_track("t1")],
    );
    let events = engine.subscribe();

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
fn undo_redo_work_after_jump() {
    let (mut engine, snapshots) = three_step_history();
    let [_, s1, s2, s3] = snapshots;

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
        } if label == "step two"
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
        } if label == "step two"
    ));
    let redone = engine.redo().unwrap();
    assert_eq!(engine.project(), &s3);
    assert!(matches!(
        redone.event,
        ProjectEvent::Redone { ref label, .. } if label == "step three"
    ));
}

#[test]
fn new_transaction_after_jump_clears_redo() {
    let (mut engine, snapshots) = three_step_history();
    let [_, s1, _, _] = snapshots;
    engine.jump_to_history(0).unwrap();
    assert_eq!(engine.project(), &s1);
    assert_eq!(engine.redo_depth(), 2);

    // Jump back to the first step and apply a new transaction: Redo is cleared, Undo keeps t1.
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
    assert_eq!(labels(&entries), ["step one", "after jump"]);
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

#[expect(
    clippy::unwrap_used,
    reason = "test setup helper is only called from #[test] functions"
)]
fn full_history_engine() -> ProjectEngine {
    let mut engine = ProjectEngine::new(Project::new(canvas())).unwrap();
    // Alternating sources keeps every step separate under the coalescing contract (4.2).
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
    engine
}

#[test]
fn history_limit_truncates_oldest_steps() {
    let engine = full_history_engine();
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
}

#[test]
fn history_jump_boundaries_hold_with_truncated_history() {
    let mut engine = full_history_engine();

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

#[expect(
    clippy::unwrap_used,
    reason = "test setup helper is only called from #[test] functions"
)]
fn human_agent_history() -> (ProjectEngine, [Project; 4]) {
    let mut engine = ProjectEngine::new(Project::new(canvas())).unwrap();
    apply(
        &mut engine,
        "setup track",
        EditSource::Human,
        vec![add_track("t1")],
    );
    let s0 = engine.project().clone();
    apply(
        &mut engine,
        "human mute",
        EditSource::Human,
        vec![EditCommand::SetProperty {
            change: PropertyChange::TrackMute {
                track_id: TrackId::from("t1"),
                mute: true,
            },
        }],
    );
    let s1 = engine.project().clone();
    apply(
        &mut engine,
        "agent hide",
        EditSource::Agent,
        vec![EditCommand::SetProperty {
            change: PropertyChange::TrackHidden {
                track_id: TrackId::from("t1"),
                hidden: true,
            },
        }],
    );
    let s2 = engine.project().clone();
    apply(
        &mut engine,
        "human work area",
        EditSource::Human,
        vec![set_work_area(0, 1_000_000)],
    );
    let s3 = engine.project().clone();
    (engine, [s0, s1, s2, s3])
}

#[test]
fn human_agent_human_alternation_metadata_and_changes() {
    let (engine, _) = human_agent_history();
    let entries = engine.history_entries();
    assert_eq!(
        labels(&entries),
        ["setup track", "human mute", "agent hide", "human work area"]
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
    assert_eq!(
        entries.iter().map(|entry| entry.source).collect::<Vec<_>>(),
        [
            EditSource::Human,
            EditSource::Human,
            EditSource::Agent,
            EditSource::Human,
        ]
    );
    assert_eq!(
        entries
            .iter()
            .map(|entry| entry.revision)
            .collect::<Vec<_>>(),
        [1, 2, 3, 4]
    );
    for (position, entry) in entries.iter().enumerate() {
        assert_eq!(entry.index, position);
    }
    assert_tracks(&entries[1].changed_entities, &["t1"]);
    assert!(!entries[1].changed_entities.work_area_changed);
    assert_tracks(&entries[2].changed_entities, &["t1"]);
    assert!(!entries[2].changed_entities.work_area_changed);
    assert!(entries[3].changed_entities.work_area_changed);
    assert!(entries[3].changed_entities.tracks.is_empty());
}

#[test]
fn jumps_between_human_agent_steps_transfer_snapshots() {
    let (mut engine, snapshots) = human_agent_history();
    let [_, s1, _, s3] = snapshots;

    // Jumps across independent steps transfer snapshots without coalescing or rewriting metadata.
    assert_eq!(engine.jump_to_history(1).unwrap(), 5);
    assert_eq!(engine.project(), &s1);
    assert!(engine.project().timeline.tracks[0].mute);
    assert!(!engine.project().timeline.tracks[0].hidden);
    assert_eq!(engine.project().timeline.work_area, None);
    assert_eq!(
        states(&engine.history_entries()),
        [
            HistoryState::Applied,
            HistoryState::Current,
            HistoryState::Redoable,
            HistoryState::Redoable,
        ]
    );
    assert_eq!(
        labels(&engine.history_entries()),
        ["setup track", "human mute", "agent hide", "human work area"]
    );

    assert_eq!(engine.jump_to_history(3).unwrap(), 6);
    assert_eq!(engine.project(), &s3);
    assert!(engine.project().timeline.tracks[0].mute);
    assert!(engine.project().timeline.tracks[0].hidden);
    assert_eq!(engine.project().timeline.work_area, Some((0, 1_000_000)));
}

#[test]
fn jumps_back_to_middle_and_zero_restore_snapshots() {
    let (mut engine, snapshots) = human_agent_history();
    let [s0, _, s2, s3] = snapshots;
    assert_eq!(engine.jump_to_history(3).unwrap(), 4);
    assert_eq!(engine.project(), &s3);

    assert_eq!(engine.jump_to_history(2).unwrap(), 5);
    assert_eq!(engine.project(), &s2);
    assert!(engine.project().timeline.tracks[0].mute);
    assert!(engine.project().timeline.tracks[0].hidden);
    assert_eq!(engine.project().timeline.work_area, None);
    assert_eq!(engine.undo_depth(), 3);
    assert_eq!(engine.redo_depth(), 1);

    assert_eq!(engine.jump_to_history(0).unwrap(), 6);
    assert_eq!(engine.project(), &s0);
    assert!(!engine.project().timeline.tracks[0].mute);
    assert!(!engine.project().timeline.tracks[0].hidden);
    assert_eq!(engine.project().timeline.work_area, None);
    let entries = engine.history_entries();
    assert_eq!(entries[2].source, EditSource::Agent);
    assert_eq!(entries[2].revision, 3);
    assert_tracks(&entries[2].changed_entities, &["t1"]);
}

#[expect(
    clippy::unwrap_used,
    reason = "test setup helper is only called from #[test] functions"
)]
fn forward_jumped_engine() -> ProjectEngine {
    let mut engine = ProjectEngine::new(Project::new(canvas())).unwrap();
    apply(
        &mut engine,
        "setup",
        EditSource::Human,
        vec![
            add_asset("v1"),
            add_track("t1"),
            add_clip("t1", media_clip("c1", "v1", 0, 1_000_000)),
            add_effect("c1", "fx1"),
        ],
    );
    apply(
        &mut engine,
        "remove effect",
        EditSource::Human,
        vec![EditCommand::RemoveEffect {
            clip_id: ClipId::from("c1"),
            effect_id: EffectId::from("fx1"),
        }],
    );
    apply(
        &mut engine,
        "remove clip",
        EditSource::Human,
        vec![EditCommand::RemoveClip {
            clip_id: ClipId::from("c1"),
        }],
    );
    apply(
        &mut engine,
        "remove asset",
        EditSource::Human,
        vec![EditCommand::RemoveAsset {
            asset_id: AssetId::from("v1"),
        }],
    );
    apply(
        &mut engine,
        "remove track",
        EditSource::Human,
        vec![EditCommand::RemoveTrack {
            track_id: TrackId::from("t1"),
        }],
    );
    for _ in 0..4 {
        engine.undo().unwrap();
    }
    engine.jump_to_history(4).unwrap();
    engine
}

#[test]
fn forward_jump_preserves_retired_ids() {
    let mut engine = ProjectEngine::new(Project::new(canvas())).unwrap();
    apply(
        &mut engine,
        "setup",
        EditSource::Human,
        vec![
            add_asset("v1"),
            add_track("t1"),
            add_clip("t1", media_clip("c1", "v1", 0, 1_000_000)),
            add_effect("c1", "fx1"),
        ],
    );
    let setup_state = engine.project().clone();
    apply(
        &mut engine,
        "remove effect",
        EditSource::Human,
        vec![EditCommand::RemoveEffect {
            clip_id: ClipId::from("c1"),
            effect_id: EffectId::from("fx1"),
        }],
    );
    apply(
        &mut engine,
        "remove clip",
        EditSource::Human,
        vec![EditCommand::RemoveClip {
            clip_id: ClipId::from("c1"),
        }],
    );
    apply(
        &mut engine,
        "remove asset",
        EditSource::Human,
        vec![EditCommand::RemoveAsset {
            asset_id: AssetId::from("v1"),
        }],
    );
    apply(
        &mut engine,
        "remove track",
        EditSource::Human,
        vec![EditCommand::RemoveTrack {
            track_id: TrackId::from("t1"),
        }],
    );
    for _ in 0..4 {
        engine.undo().unwrap();
    }
    let events = engine.subscribe();
    assert_eq!(engine.project(), &setup_state);
    assert_eq!(engine.undo_depth(), 1);
    assert_eq!(engine.redo_depth(), 4);
    assert_eq!(
        labels(&engine.history_entries()),
        [
            "setup",
            "remove effect",
            "remove clip",
            "remove asset",
            "remove track",
        ]
    );

    // Jump forward across all four removal steps transfers snapshots atomically.
    assert_eq!(engine.jump_to_history(4).unwrap(), 10);
    assert!(engine.project().timeline.tracks.is_empty());
    assert!(engine.project().assets.is_empty());
    assert_eq!(engine.undo_depth(), 5);
    assert_eq!(engine.redo_depth(), 0);
    let notification = events.try_recv().unwrap();
    assert_eq!(
        notification.event,
        ProjectEvent::HistoryJumped {
            revision: 10,
            from_index: Some(0),
            to_index: 4,
            label: "remove track".to_owned(),
            source: EditSource::Human,
        }
    );
    assert_eq!(notification.snapshot.project(), engine.project());
    assert!(events.try_recv().is_err());

    assert_eq!(engine.fresh_track_id("t1").as_str(), "t1_2");
    assert_eq!(engine.fresh_clip_id("c1").as_str(), "c1_2");
    assert_eq!(engine.fresh_effect_id("fx1").as_str(), "fx1_2");
}

#[test]
fn forward_jump_retired_ids_reject_reuse() {
    let mut engine = forward_jumped_engine();
    let events = engine.subscribe();

    // Seed active entities while the IDs removed by the forward jump stay retired.
    apply(
        &mut engine,
        "seed",
        EditSource::Human,
        vec![
            add_asset("v2"),
            add_track("t2"),
            add_clip("t2", media_clip("c2", "v2", 0, 1_000_000)),
        ],
    );
    assert!(events.try_recv().is_ok());
    let before_reuse = engine.project().clone();
    let revision_before = engine.revision();
    let undo_depth_before = engine.undo_depth();
    for (label, command, kind) in [
        ("reuse track", add_track("t1"), "track"),
        ("reuse asset", add_asset("v1"), "asset"),
        (
            "reuse clip",
            add_clip("t2", media_clip("c1", "v2", 2_000_000, 1_000_000)),
            "clip",
        ),
        ("reuse effect", add_effect("c2", "fx1"), "effect"),
    ] {
        let error = engine
            .apply(tx(label, EditSource::Human, vec![command]))
            .unwrap_err();
        assert!(matches!(
            error,
            CoreError::DuplicateId { kind: actual, .. } if actual == kind
        ));
        assert_eq!(engine.project(), &before_reuse);
        assert_eq!(engine.revision(), revision_before);
        assert_eq!(engine.undo_depth(), undo_depth_before);
        assert!(events.try_recv().is_err());
    }
}

#[test]
fn source_insert_splits_and_shifts_only_unlocked_tracks_in_one_step() -> Result<(), CoreError> {
    use kerframe_core::RippleScope;
    let mut engine = ProjectEngine::new(Project::new(canvas()))?;
    let mut locked = Track::new("locked".into(), TrackKind::Video, "locked");
    locked
        .clips
        .push(Arc::new(media_clip("fixed", "asset", 0, 1_000_000)));
    locked.locked = true;
    engine.apply(tx(
        "Setup",
        EditSource::Human,
        vec![
            add_asset("asset"),
            add_track("a"),
            add_track("b"),
            EditCommand::AddTrack { track: locked },
            add_clip("a", media_clip("original", "asset", 0, 1_000_000)),
            add_clip("b", media_clip("neighbor", "asset", 500_000, 500_000)),
        ],
    ))?;
    let insert = |track: &str| EditCommand::InsertClip {
        track_id: track.into(),
        clip: Box::new(media_clip("new", "asset", 500_000, 200_000)),
        ripple_scope: RippleScope::AllUnlockedTracks,
    };
    assert!(
        engine
            .apply(tx("Locked", EditSource::Human, vec![insert("locked")]))
            .is_err()
    );
    let outcome = engine.apply(tx("Insert", EditSource::Human, vec![insert("a")]))?;
    let tracks = &outcome.snapshot.project().timeline.tracks;
    assert_eq!(tracks[0].clips.len(), 3);
    assert_eq!(tracks[0].clips[2].source_in, 500_000);
    assert_eq!(tracks[0].clips[2].timeline_start, 700_000);
    assert_eq!(tracks[1].clips[0].timeline_start, 700_000);
    assert_eq!(tracks[2].clips.len(), 1);
    assert_eq!(tracks[2].clips[0].duration, 1_000_000);
    assert_eq!(engine.history_entries().len(), 2);
    let restored = engine.undo()?;
    assert_eq!(
        restored.snapshot.project().timeline.tracks[0].clips.len(),
        1
    );
    assert_eq!(
        restored.snapshot.project().timeline.tracks[1].clips[0].timeline_start,
        500_000
    );
    Ok(())
}

#[test]
fn insert_clip_reassigns_linked_split_halves_and_ignores_unlinked_clips() -> Result<(), CoreError> {
    use kerframe_core::{LinkGroupId, RippleScope};
    let mut engine = ProjectEngine::new(Project::new(canvas()))?;
    let mut linked = media_clip("linked", "asset", 0, 1_000_000);
    linked.link_group = Some(LinkGroupId::from("g"));
    let mut partner = media_clip("partner", "asset", 0, 1_000_000);
    partner.link_group = Some(LinkGroupId::from("g"));
    let unrelated = media_clip("unrelated", "asset", 3_000_000, 500_000);
    let mut inserted = media_clip("new", "asset", 500_000, 300_000);
    inserted.link_group = Some(LinkGroupId::from("g"));
    inserted.audio.crossfade_out = Some(kerframe_core::AudioCrossfade {
        next_clip_id: ClipId::from("x"),
        duration_us: 100_000,
        curve: Default::default(),
    });
    engine.apply(tx(
        "Setup",
        EditSource::Human,
        vec![
            add_asset("asset"),
            add_track("v1"),
            add_track("v2"),
            add_clip("v1", linked),
            add_clip("v2", partner),
            EditCommand::InsertClip {
                track_id: "v2".into(),
                clip: Box::new(unrelated),
                ripple_scope: RippleScope::TrackOnly,
            },
        ],
    ))?;
    let outcome = engine.apply(tx(
        "Insert linked",
        EditSource::Human,
        vec![EditCommand::InsertClip {
            track_id: "v1".into(),
            clip: Box::new(inserted),
            ripple_scope: RippleScope::LinkedTracks,
        }],
    ))?;
    let tracks = &outcome.snapshot.project().timeline.tracks;
    let v1 = tracks
        .iter()
        .find(|t| t.id.as_str() == "v1")
        .ok_or_else(|| CoreError::validation("v1"))?;
    let v2 = tracks
        .iter()
        .find(|t| t.id.as_str() == "v2")
        .ok_or_else(|| CoreError::validation("v2"))?;
    let inserted = v1
        .clips
        .iter()
        .find(|c| c.id.as_str() == "new")
        .ok_or_else(|| CoreError::validation("new"))?;
    assert_eq!(inserted.timeline_start, 500_000);
    assert!(inserted.audio.crossfade_out.is_none());
    assert_eq!(
        inserted.link_group, None,
        "single incoming group must not join existing g"
    );
    let left_v1 = v1
        .clips
        .iter()
        .find(|c| c.id.as_str() == "linked")
        .ok_or_else(|| CoreError::validation("left"))?;
    let right_v1 = v1
        .clips
        .iter()
        .find(|c| c.timeline_start == 800_000)
        .ok_or_else(|| CoreError::validation("right v1"))?;
    assert_eq!(
        left_v1.link_group.as_ref().map(LinkGroupId::as_str),
        Some("g")
    );
    let left_v2 = v2
        .clips
        .iter()
        .find(|c| c.id.as_str() == "partner")
        .ok_or_else(|| CoreError::validation("partner"))?;
    let right_v2 = v2
        .clips
        .iter()
        .find(|c| c.timeline_start == 800_000)
        .ok_or_else(|| CoreError::validation("right v2"))?;
    assert_eq!(
        left_v2.link_group.as_ref().map(LinkGroupId::as_str),
        Some("g")
    );
    assert!(right_v1.link_group.is_some());
    assert_eq!(right_v1.link_group, right_v2.link_group);
    assert_ne!(
        right_v1.link_group.as_ref().map(LinkGroupId::as_str),
        Some("g")
    );
    let unrelated = v2
        .clips
        .iter()
        .find(|c| c.id.as_str() == "unrelated")
        .ok_or_else(|| CoreError::validation("unrelated"))?;
    assert_eq!(unrelated.timeline_start, 3_000_000);
    Ok(())
}

#[test]
fn insert_clip_transaction_shares_fresh_link_group_between_inserted_clips() -> Result<(), CoreError>
{
    use kerframe_core::{LinkGroupId, RippleScope};
    let mut engine = ProjectEngine::new(Project::new(canvas()))?;
    engine.apply(tx(
        "Setup",
        EditSource::Human,
        vec![add_asset("asset"), add_track("v1"), add_track("v2")],
    ))?;
    let mut first = media_clip("new_v", "asset", 0, 500_000);
    first.link_group = Some(LinkGroupId::from("incoming"));
    let mut second = media_clip("new_a", "asset", 0, 500_000);
    second.link_group = Some(LinkGroupId::from("incoming"));
    let outcome = engine.apply(tx(
        "Insert pair",
        EditSource::Human,
        vec![
            EditCommand::InsertClip {
                track_id: "v1".into(),
                clip: Box::new(first),
                ripple_scope: RippleScope::TrackOnly,
            },
            EditCommand::InsertClip {
                track_id: "v2".into(),
                clip: Box::new(second),
                ripple_scope: RippleScope::TrackOnly,
            },
        ],
    ))?;
    let tracks = &outcome.snapshot.project().timeline.tracks;
    let a = tracks[0]
        .clips
        .first()
        .ok_or_else(|| CoreError::validation("a"))?;
    let b = tracks[1]
        .clips
        .first()
        .ok_or_else(|| CoreError::validation("b"))?;
    assert!(a.link_group.is_some());
    assert_eq!(a.link_group, b.link_group);
    assert_ne!(
        a.link_group.as_ref().map(LinkGroupId::as_str),
        Some("incoming")
    );
    Ok(())
}

#[test]
fn insert_plus_overwrite_pair_keeps_shared_fresh_link_group() -> Result<(), CoreError> {
    use kerframe_core::{LinkGroupId, RippleScope};
    let mut engine = ProjectEngine::new(Project::new(canvas()))?;
    engine.apply(tx(
        "Setup",
        EditSource::Human,
        vec![
            add_audio_asset("asset"),
            add_track("v1"),
            EditCommand::AddTrack {
                track: Track::new("a1".into(), TrackKind::Audio, "a1"),
            },
        ],
    ))?;
    let mut video = media_clip("new_v", "asset", 0, 500_000);
    video.link_group = Some(LinkGroupId::from("incoming"));
    let mut audio = media_clip("new_a", "asset", 0, 500_000);
    audio.link_group = Some(LinkGroupId::from("incoming"));
    let outcome = engine.apply(tx(
        "Place source",
        EditSource::Human,
        vec![
            EditCommand::InsertClip {
                track_id: "v1".into(),
                clip: Box::new(video),
                ripple_scope: RippleScope::AllUnlockedTracks,
            },
            EditCommand::OverwriteClip {
                track_id: "a1".into(),
                clip: Box::new(audio),
            },
        ],
    ))?;
    let tracks = &outcome.snapshot.project().timeline.tracks;
    let new_v = tracks[0]
        .clips
        .iter()
        .find(|clip| clip.id.as_str() == "new_v")
        .ok_or_else(|| CoreError::validation("new_v"))?;
    let new_a = tracks[1]
        .clips
        .iter()
        .find(|clip| clip.id.as_str() == "new_a")
        .ok_or_else(|| CoreError::validation("new_a"))?;
    assert!(new_v.link_group.is_some());
    assert_eq!(new_v.link_group, new_a.link_group);
    assert_ne!(
        new_v.link_group.as_ref().map(LinkGroupId::as_str),
        Some("incoming")
    );
    Ok(())
}

fn linked_insert_engine() -> Result<ProjectEngine, CoreError> {
    let mut engine = ProjectEngine::new(Project::new(canvas()))?;
    let mut old_v = media_clip("old_v", "asset", 0, 1_000_000);
    old_v.link_group = Some(LinkGroupId::from("g"));
    let mut old_a = media_clip("old_a", "asset", 0, 1_000_000);
    old_a.link_group = Some(LinkGroupId::from("g"));
    engine.apply(tx(
        "Setup",
        EditSource::Human,
        vec![
            add_audio_asset("asset"),
            add_track("v1"),
            add_track("v2"),
            EditCommand::AddTrack {
                track: Track::new("a1".into(), TrackKind::Audio, "a1"),
            },
            add_clip("v1", old_v),
            add_clip("a1", old_a),
        ],
    ))?;
    let mut extra_v = media_clip("new_extra", "asset", 0, 500_000);
    extra_v.link_group = Some(LinkGroupId::from("incoming"));
    let mut new_v = media_clip("new_v", "asset", 500_000, 500_000);
    new_v.link_group = Some(LinkGroupId::from("incoming"));
    let mut new_a = media_clip("new_a", "asset", 500_000, 500_000);
    new_a.link_group = Some(LinkGroupId::from("incoming"));
    engine.apply(tx(
        "Place source",
        EditSource::Human,
        vec![
            EditCommand::InsertClip {
                track_id: "v2".into(),
                clip: Box::new(extra_v),
                ripple_scope: RippleScope::TrackOnly,
            },
            EditCommand::InsertClip {
                track_id: "v1".into(),
                clip: Box::new(new_v),
                ripple_scope: RippleScope::LinkedTracks,
            },
            EditCommand::OverwriteClip {
                track_id: "a1".into(),
                clip: Box::new(new_a),
            },
        ],
    ))?;
    Ok(engine)
}

#[test]
fn linked_video_audio_insert_shifts_once_and_avoids_link_group_collision() -> Result<(), CoreError>
{
    let engine = linked_insert_engine()?;
    let project = engine.project();
    let tracks = &project.timeline.tracks;
    let v1 = tracks
        .iter()
        .find(|track| track.id.as_str() == "v1")
        .ok_or_else(|| CoreError::validation("v1"))?;
    let v2 = tracks
        .iter()
        .find(|track| track.id.as_str() == "v2")
        .ok_or_else(|| CoreError::validation("v2"))?;
    let a1 = tracks
        .iter()
        .find(|track| track.id.as_str() == "a1")
        .ok_or_else(|| CoreError::validation("a1"))?;
    let right_v = v1
        .clips
        .iter()
        .find(|clip| clip.id.as_str() != "old_v" && clip.id.as_str() != "new_v")
        .ok_or_else(|| CoreError::validation("right_v"))?;
    let right_a = a1
        .clips
        .iter()
        .find(|clip| clip.id.as_str() != "old_a" && clip.id.as_str() != "new_a")
        .ok_or_else(|| CoreError::validation("right_a"))?;
    assert_eq!(right_v.timeline_start, 1_000_000);
    assert_eq!(right_a.timeline_start, 1_000_000);
    assert!(right_v.link_group.is_some());
    assert_eq!(right_v.link_group, right_a.link_group);
    assert_ne!(
        right_v.link_group.as_ref().map(LinkGroupId::as_str),
        Some("g")
    );
    let placed: Vec<_> = v2
        .clips
        .iter()
        .chain(v1.clips.iter())
        .chain(a1.clips.iter())
        .filter(|clip| matches!(clip.id.as_str(), "new_extra" | "new_v" | "new_a"))
        .collect();
    assert_eq!(placed.len(), 3);
    for clip in &placed {
        assert_eq!(clip.link_group, placed[0].link_group);
        assert_ne!(clip.link_group, right_v.link_group);
        assert_ne!(
            clip.link_group.as_ref().map(LinkGroupId::as_str),
            Some("incoming")
        );
    }
    assert_eq!(
        placed[0].link_group.as_ref().map(LinkGroupId::as_str),
        Some("group_insert_1")
    );
    assert_eq!(
        right_v.link_group.as_ref().map(LinkGroupId::as_str),
        Some("group_insert_2")
    );
    Ok(())
}
