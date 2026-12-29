use std::fs;

use super::*;
use kerframe_core::{CanvasSettings, Project, scan_recovery_candidates};

fn edit() -> JournalOp {
    JournalOp::Apply {
        transaction: kerframe_core::Transaction::new(
            "Add track",
            kerframe_core::EditSource::Human,
            vec![kerframe_core::EditCommand::AddTrack {
                track: kerframe_core::Track::new(
                    kerframe_core::TrackId::from("v1"),
                    kerframe_core::TrackKind::Video,
                    "V1",
                ),
            }],
        ),
    }
}

fn rolling_count(root: &Path) -> usize {
    fn walk(dir: &Path) -> usize {
        let Ok(entries) = fs::read_dir(dir) else {
            return 0;
        };
        entries
            .filter_map(Result::ok)
            .map(|entry| {
                let path = entry.path();
                if path.is_dir() { walk(&path) } else { 1 }
            })
            .sum()
    }

    let autosaves = root.join("autosaves");
    walk(&autosaves)
}

fn snapshot(revision: u64, name: &str) -> Arc<ProjectSnapshot> {
    let mut project = Project::new(CanvasSettings::default());
    project.metadata.name = name.to_owned();
    Arc::new(ProjectSnapshot::new(revision, project))
}

#[test]
fn history_after_save_survives_crash_and_stale_journal() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().join("recovery");
    let mut core = AutosaveCore::new(
        AutosaveConfig::new(root.clone(), dir.path().join("autosaves"), 5, 5),
        Arc::new(ArcSwapOption::empty()),
    );
    let now = Duration::ZERO;
    let mut engine = kerframe_core::ProjectEngine::new(Project::new(CanvasSettings::default()))?;
    core.attach_project(engine.snapshot(), None, 0, false, None, now)?;
    let op = edit();
    let JournalOp::Apply { transaction } = op.clone() else {
        return Err("expected transaction".into());
    };
    let saved = engine.apply(transaction)?.snapshot;
    core.record_change(Arc::clone(&saved), 1, Some(op), now)?;
    let path = journal_path(&core.session.as_ref().ok_or("missing session")?.dir);
    let old_journal = fs::read(&path)?;
    core.notify_saved(&saved, &dir.path().join("project.kerframe.json"), 1, now)?;
    let undone = engine.undo()?.snapshot;
    core.record_change(Arc::clone(&undone), 2, Some(JournalOp::Undo), now)?;
    assert_eq!(core.dirty_timeout(now), Some(Duration::from_secs(5)));
    drop(core);
    let recover = || -> Result<Project, Box<dyn std::error::Error>> {
        let candidates = scan_recovery_candidates(&root, None);
        let candidate = candidates.first().ok_or("missing candidate")?;
        Ok(kerframe_core::load_recovered_project(candidate)?.project)
    };
    assert_eq!(&recover()?, undone.project());
    // Simulate process death between checkpoint rename and journal truncation.
    fs::write(path, old_journal)?;
    assert_eq!(&recover()?, undone.project());
    Ok(())
}

#[test]
fn full_queue_keeps_save_and_project_switch_in_order() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().join("recovery");
    let (tx, rx) = bounded(1);
    let events = Arc::new(EventSignal::new());
    let queue = Arc::new(Mutex::new(VecDeque::new()));
    let handle = AutosaveHandle {
        tx,
        events: Arc::clone(&events),
        queue: Arc::clone(&queue),
    };
    for _ in 0..COMMAND_CAPACITY {
        handle.update_config(60, 5);
    }
    assert!(handle.attach_project(snapshot(0, "first"), None, 0, false, None));
    handle.record_change(snapshot(1, "old edit"), 1, edit());
    assert!(handle.attach_project(snapshot(2, "second"), None, 2, false, None));
    let path = dir.path().join("second.kerframe.json");
    handle.notify_saved(snapshot(2, "second"), path.clone(), 2);
    for revision in 3..=500 {
        handle.record_change(
            snapshot(revision, &format!("edit {revision}")),
            revision,
            edit(),
        );
    }
    assert_eq!(
        queue.lock().map_err(|_| "poisoned queue")?.len(),
        COMMAND_CAPACITY + 5
    );
    drop(handle);
    run_worker(
        &rx,
        &events,
        &queue,
        AutosaveConfig::new(root.clone(), dir.path().join("autosaves"), 5, 5),
        Arc::new(ArcSwapOption::empty()),
    );
    assert!(events.pop().is_none());
    let candidates = scan_recovery_candidates(&root, None);
    assert_eq!(candidates.len(), 1);
    let recovered = kerframe_core::load_recovered_project(&candidates[0])?;
    assert_eq!(
        recovered.original_project_path,
        Some(normalize_project_path(&path))
    );
    assert_eq!(recovered.project.metadata.name, "edit 500");
    assert_eq!(rolling_count(dir.path()), 0);
    Ok(())
}

#[test]
fn threshold_dirty_gate_and_update_config_apply_without_sleeping()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().join("root");
    let recovery_root = root.join("recovery");
    let autosaves_root = root.join("autosaves");
    let target = Arc::new(ArcSwapOption::empty());
    let config = AutosaveConfig::new(recovery_root, autosaves_root, 5, 5);
    let mut core = AutosaveCore::new(config, Arc::clone(&target));
    let base = Duration::ZERO;
    core.attach_project(snapshot(0, "initial"), None, 0, false, None, base)?;

    // Clean project: deadline ticks produce zero files.
    core.tick(base + Duration::from_secs(30))?;
    assert_eq!(rolling_count(&root), 0);
    assert!(
        core.session
            .as_ref()
            .is_some_and(|session| session.seq == 0),
        "clean ticks must not touch the journal"
    );

    // One committed change writes the journal immediately but waits for the threshold.
    core.record_change(
        snapshot(1, "edited"),
        1,
        Some(edit()),
        base + Duration::from_secs(1),
    )?;
    let session_dir = core
        .session
        .as_ref()
        .map(|session| session.dir.clone())
        .ok_or("active session")?;
    assert!(fs::metadata(journal_path(&session_dir))?.len() > 0);
    core.tick(base + Duration::from_secs(4))?;
    assert_eq!(rolling_count(&root), 0);
    core.tick(base + Duration::from_secs(5))?;
    assert_eq!(rolling_count(&root), 1);
    assert_eq!(fs::metadata(journal_path(&session_dir))?.len(), 0);
    // Subsequent idle deadline ticks do nothing.
    core.tick(base + Duration::from_secs(60))?;
    assert_eq!(rolling_count(&root), 1);
    core.close_clean_session()?;

    // UpdateConfig with a lower interval compacts immediately for already-dirty edits.
    let root_b = dir.path().join("root-b");
    let target_b = Arc::new(ArcSwapOption::empty());
    let mut core_b = AutosaveCore::new(
        AutosaveConfig::new(root_b.join("recovery"), root_b.join("autosaves"), 60, 5),
        target_b,
    );
    core_b.attach_project(snapshot(0, "initial"), None, 0, false, None, base)?;
    core_b.record_change(snapshot(1, "edited"), 1, Some(edit()), base)?;
    core_b.tick(base + Duration::from_secs(30))?;
    assert_eq!(rolling_count(&root_b), 0);
    core_b.update_config(5, 5, base + Duration::from_secs(31))?;
    assert_eq!(rolling_count(&root_b), 1);
    core_b.close_clean_session()?;
    Ok(())
}

#[test]
fn clean_exit_removes_session_but_keeps_rolling_autosaves() -> Result<(), Box<dyn std::error::Error>>
{
    let dir = tempfile::tempdir()?;
    let root = dir.path().join("root");
    let recovery_root = root.join("recovery");
    let autosaves_root = root.join("autosaves");
    let target = Arc::new(ArcSwapOption::empty());
    let mut core = AutosaveCore::new(
        AutosaveConfig::new(recovery_root.clone(), autosaves_root, 5, 5),
        Arc::clone(&target),
    );
    let base = Duration::ZERO;
    core.attach_project(snapshot(0, "initial"), None, 0, true, None, base)?;
    let session_dir = core
        .session
        .as_ref()
        .map(|session| session.dir.clone())
        .ok_or("active session")?;
    core.record_change(snapshot(1, "edited"), 1, Some(edit()), base)?;
    core.tick(base + Duration::from_secs(6))?;
    assert_eq!(rolling_count(&root), 1);
    core.close_clean_session()?;
    assert!(!session_dir.exists());
    assert_eq!(
        rolling_count(&root),
        1,
        "rolling backups survive clean exit"
    );
    assert!(target.load_full().is_none());
    assert!(scan_recovery_candidates(&recovery_root, None).is_empty());
    Ok(())
}

#[test]
fn service_thread_acknowledges_clean_close() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let recovery_root = dir.path().join("recovery");
    let autosaves_root = dir.path().join("autosaves");
    let target = Arc::new(ArcSwapOption::empty());
    let service = AutosaveService::start(
        AutosaveConfig::new(recovery_root.clone(), autosaves_root, 5, 5),
        Arc::clone(&target),
    )?;
    let handle = service.handle();
    assert!(handle.attach_project(snapshot(0, "threaded"), None, 0, true, None));
    assert!(handle.mark_clean_and_close(Duration::from_secs(2)));
    assert!(scan_recovery_candidates(&recovery_root, None).is_empty());
    assert!(target.load_full().is_none());
    drop(handle);
    service.shutdown_thread();
    Ok(())
}

#[test]
fn split_replays_retired_id_collision_across_checkpoint_without_compacting()
-> Result<(), Box<dyn std::error::Error>> {
    use kerframe_core::{
        Clip, ClipId, EditCommand, EditSource, ProjectEngine, TextClipData, Track, TrackId,
        TrackKind, Transaction,
    };
    let dir = tempfile::tempdir()?;
    let root = dir.path().join("recovery");
    let target = Arc::new(ArcSwapOption::empty());
    let mut core = AutosaveCore::new(
        AutosaveConfig::new(root.clone(), dir.path().join("autosaves"), 5, 5),
        Arc::clone(&target),
    );
    let mut project = Project::new(CanvasSettings::default());
    let mut track = Track::new(TrackId::from("titles"), TrackKind::OverlayText, "Titles");
    for (name, start) in [("a", 0), ("a_split_500000", 1_000_000)] {
        track.push_clip(Clip::new_text(
            ClipId::from(name),
            TextClipData::plain("Title"),
            start,
            1_000_000,
        ));
    }
    project.push_track(track);
    let mut engine = ProjectEngine::new(project)?;
    core.attach_project(engine.snapshot(), None, 0, false, None, Duration::ZERO)?;
    let commands = [
        EditCommand::RemoveClip {
            clip_id: ClipId::from("a_split_500000"),
        },
        EditCommand::SplitClip {
            clip_id: ClipId::from("a"),
            at_us: 500_000,
        },
        EditCommand::RemoveClip {
            clip_id: ClipId::from("a_split_500000_2"),
        },
    ];
    for command in commands {
        let transaction = Transaction::new("edit", EditSource::Human, vec![command]);
        let outcome = engine.apply(transaction.clone())?;
        let op = JournalOp::applied(transaction, &outcome);
        core.record_change(
            outcome.snapshot,
            engine.revision(),
            Some(op),
            Duration::from_secs(5),
        )?;
        if engine.revision() == 1 {
            core.compact_session(Duration::from_secs(5))?;
        }
    }
    let published = target.load_full().ok_or("recovery target")?;
    assert_eq!(published.meta_template.checkpoint_revision, 1);
    let bytes = fs::read(journal_path(&published.session_dir))?;
    assert_eq!(bytes.first(), Some(&b'{'));
    drop(core);
    let candidate = scan_recovery_candidates(&root, None)
        .pop()
        .ok_or("missing candidate")?;
    assert_eq!(candidate.effective_revision, 3);
    let restored = kerframe_core::load_recovered_project(&candidate)?;
    assert_eq!(&restored.project, engine.project());
    assert!(restored.warnings.is_empty());
    Ok(())
}

#[test]
fn metadata_tracks_dirty_transition_and_history_without_rewriting_each_edit()
-> Result<(), Box<dyn std::error::Error>> {
    use kerframe_core::persistence::recovery::read_session_meta;
    let dir = tempfile::tempdir()?;
    let target = Arc::new(ArcSwapOption::empty());
    let config = AutosaveConfig::new(
        dir.path().join("recovery"),
        dir.path().join("autosaves"),
        1,
        5,
    );
    assert_eq!(config.interval_s, 5);
    let mut core = AutosaveCore::new(config, Arc::clone(&target));
    let now = Duration::ZERO;
    core.attach_project(snapshot(0, "a"), None, 0, false, None, now)?;
    core.update_config(0, 5, now)?;
    assert_eq!(core.config.interval_s, 5);
    core.record_change(snapshot(1, "a"), 1, Some(edit()), now)?;
    let path = target.load_full().ok_or("target")?.session_dir.clone();
    assert!(read_session_meta(&path)?.has_unsaved_changes);
    core.record_change(snapshot(2, "a"), 2, Some(edit()), now)?;
    assert_eq!(read_session_meta(&path)?.latest_revision, 1);
    core.record_change(snapshot(3, "renamed"), 3, Some(edit()), now)?;
    assert_eq!(
        target
            .load_full()
            .ok_or("target")?
            .meta_template
            .project_name,
        "renamed"
    );
    core.record_change(snapshot(4, "a"), 4, Some(JournalOp::Undo), now)?;
    let published = target.load_full().ok_or("target")?;
    assert_eq!(published.meta_template.checkpoint_revision, 4);
    assert_eq!(published.meta_template, read_session_meta(&path)?);
    core.notify_saved(
        &snapshot(3, "renamed"),
        &dir.path().join("saved.kerframe.json"),
        3,
        now,
    )?;
    assert_eq!(read_session_meta(&path)?.project_name, "a");
    assert!(read_session_meta(&path)?.has_unsaved_changes);
    Ok(())
}
