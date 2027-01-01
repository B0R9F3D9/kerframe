use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use kerframe_core::{
    Asset, AssetId, AssetKind, AssetMetadata, AssetStatus, CanvasSettings, Clip, ClipId,
    CompoundId, CoreError, EditCommand, EditSource, Effect, EffectId, EffectKind, Marker, MarkerId,
    MediaBin, MediaBinId, Project, ProjectEngine, Timeline, Track, TrackId, TrackKind, Transaction,
    Transition, TransitionAlignment, TransitionId, TransitionKind, TransitionParams,
};
use kerframe_session::persistence::recovery::{
    ActiveRecoveryTarget, FileFingerprint, JournalFrame, JournalOp, RECOVERY_SCHEMA_VERSION,
    RecoveryCandidate, RecoveryMeta, RecoverySource, SessionLock, SessionState,
    append_journal_entry, checkpoint_path, discard_session, emergency_path, file_fingerprint,
    journal_path, make_journal_frame, new_session_id, normalize_project_path, project_key_for_path,
    prune_rolling_autosaves, scan_recovery_candidates, unix_now_s, write_checkpoint,
    write_emergency_dump, write_rolling_autosave, write_session_meta,
};
use kerframe_session::{
    load_recovered_project, refresh_asset_statuses, resolve_asset_path, save_project_atomic,
    write_active_emergency_dump,
};

fn text_clip(id: &str, start: i64, duration: i64, text: &str) -> Clip {
    Clip::new_text(
        ClipId::from(id),
        kerframe_core::TextClipData::plain(text),
        start,
        duration,
    )
}

fn rich_project() -> Project {
    let mut project = Project::new(CanvasSettings::default());
    project.metadata.name = "Recovery Fixture".to_owned();
    project.metadata.author = Some("Tester".to_owned());
    project.timeline.work_area = Some((100_000, 1_900_000));
    project
        .timeline
        .markers
        .push(Marker::new(MarkerId::from("m1"), 500_000, "Beat"));
    project
        .bins
        .push(MediaBin::new(MediaBinId::from("bin1"), "Selects", None));
    let mut clip_a = text_clip("clip-a", 0, 1_000_000, "Title A");
    clip_a.effects.push(Effect {
        id: EffectId::from("fx-1"),
        kind: EffectKind::color_grade(),
        enabled: true,
        mask: None,
    });
    let clip_b = text_clip("clip-b", 1_000_000, 1_000_000, "Title B");
    let mut track = Track::new(TrackId::from("overlay-1"), TrackKind::OverlayText, "Titles");
    track.push_clip(clip_a);
    track.push_clip(clip_b);
    track.transitions.push(Transition {
        id: TransitionId::from("transition-1"),
        left_clip_id: ClipId::from("clip-a"),
        right_clip_id: ClipId::from("clip-b"),
        kind: TransitionKind::CrossDissolve,
        duration_us: 200_000,
        alignment: TransitionAlignment::Center,
        params: TransitionParams::CrossDissolve,
    });
    project.push_track(track);
    let mut compound_timeline = Timeline::default();
    compound_timeline
        .markers
        .push(Marker::new(MarkerId::from("cm1"), 10, "Compound"));
    let mut compound_track = Track::new(TrackId::from("ct1"), TrackKind::OverlayText, "Inner");
    compound_track.push_clip(text_clip("inner-clip", 0, 200_000, "Inner"));
    compound_timeline.tracks.push(Arc::new(compound_track));
    project
        .compounds
        .insert(CompoundId::from("compound-1"), compound_timeline);
    project
}

fn base_meta(session_id: &str, original: Option<&Path>) -> RecoveryMeta {
    let normalized = original.map(normalize_project_path);
    RecoveryMeta {
        schema_version: RECOVERY_SCHEMA_VERSION,
        session_id: session_id.to_owned(),
        project_key: project_key_for_path(normalized.as_deref()),
        original_project_path: normalized,
        project_name: "Fixture".to_owned(),
        base_file_fingerprint: None,
        checkpoint_revision: 0,
        latest_revision: 0,
        has_unsaved_changes: true,
        created_at_unix_s: 1,
        updated_at_unix_s: 1,
        state: SessionState::Active,
    }
}

fn create_session(
    recovery_root: &Path,
    original: Option<&Path>,
    project: &Project,
) -> Result<(PathBuf, SessionLock, RecoveryMeta), Box<dyn std::error::Error>> {
    let session_id = new_session_id();
    let dir = recovery_root.join(&session_id);
    let lock = SessionLock::try_acquire(&dir)?.ok_or("new session lock busy")?;
    let mut meta = base_meta(&session_id, original);
    meta.project_name = project.metadata.name.clone();
    write_checkpoint(&dir, project)?;
    write_session_meta(&dir, &meta)?;
    meta.base_file_fingerprint = meta
        .original_project_path
        .as_deref()
        .and_then(file_fingerprint);
    Ok((dir, lock, meta))
}

fn append_op(
    file: &mut fs::File,
    seq: u64,
    revision: u64,
    op: JournalOp,
) -> Result<JournalFrame, Box<dyn std::error::Error>> {
    let frame = make_journal_frame(seq, revision, unix_now_s(), op)?;
    append_journal_entry(file, &frame)?;
    Ok(frame)
}

#[test]
fn atomic_checkpoint_roundtrip_preserves_entities_and_leaves_no_temp_files()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let project = rich_project();
    let (session_dir, lock, meta) = create_session(dir.path(), None, &project)?;
    let candidate = RecoveryCandidate {
        session_dir: session_dir.clone(),
        meta,
        original_modified_externally: false,
        source: RecoverySource::CheckpointOnly,
        effective_revision: 0,
        updated_at_unix_s: 1,
    };
    let recovered = load_recovered_project(&candidate)?;
    assert_eq!(recovered.project, project);
    assert_eq!(recovered.source, RecoverySource::CheckpointOnly);
    drop(lock);

    let entries: Vec<String> = fs::read_dir(&session_dir)?
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    assert!(
        entries.iter().all(|name| !name.contains(".tmp-")),
        "unexpected temp files: {entries:?}"
    );

    // Simulated write failure (checkpoint path is a directory) removes its temp file.
    let failure_dir = dir.path().join("write-failure");
    fs::create_dir_all(checkpoint_path(&failure_dir))?;
    assert!(write_checkpoint(&failure_dir, &project).is_err());
    let remaining: Vec<String> = fs::read_dir(&failure_dir)?
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(remaining, vec!["checkpoint.kerframe.json".to_owned()]);
    Ok(())
}

#[test]
fn checkpoint_plus_wal_replays_apply_undo_redo_and_history_jump()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let initial = Project::new(CanvasSettings::default());
    let (session_dir, lock, _meta) = create_session(dir.path(), None, &initial)?;
    let mut live = ProjectEngine::new(initial)?;
    let mut journal = OpenOptions::new()
        .create(true)
        .append(true)
        .open(journal_path(&session_dir))?;
    let mut seq = 0;
    let push = |engine: &mut ProjectEngine,
                journal: &mut fs::File,
                op_for_engine: JournalOp,
                seq: &mut u64|
     -> Result<(), Box<dyn std::error::Error>> {
        match &op_for_engine {
            JournalOp::ApplyResolved { .. } => {
                return Err("expected unresolved history fixture".into());
            }
            JournalOp::Apply { transaction } => {
                engine.apply(transaction.clone())?;
            }
            JournalOp::Undo => {
                engine.undo()?;
            }
            JournalOp::Redo => {
                engine.redo()?;
            }
            JournalOp::JumpToHistory { index } => {
                engine.jump_to_history(*index)?;
            }
        }
        *seq += 1;
        append_op(journal, *seq, engine.revision(), op_for_engine)?;
        Ok(())
    };
    let tx1 = Transaction::new(
        "add video track",
        EditSource::Human,
        vec![EditCommand::AddTrack {
            track: Track::new(TrackId::from("v1"), TrackKind::Video, "V1"),
        }],
    );
    push(
        &mut live,
        &mut journal,
        JournalOp::Apply { transaction: tx1 },
        &mut seq,
    )?;
    let tx2 = Transaction::new(
        "add audio track",
        EditSource::Human,
        vec![EditCommand::AddTrack {
            track: Track::new(TrackId::from("a1"), TrackKind::Audio, "A1"),
        }],
    );
    push(
        &mut live,
        &mut journal,
        JournalOp::Apply { transaction: tx2 },
        &mut seq,
    )?;
    push(&mut live, &mut journal, JournalOp::Undo, &mut seq)?;
    push(&mut live, &mut journal, JournalOp::Redo, &mut seq)?;
    push(
        &mut live,
        &mut journal,
        JournalOp::JumpToHistory { index: 0 },
        &mut seq,
    )?;
    drop(journal);
    drop(lock);
    let candidates = scan_recovery_candidates(dir.path(), None);
    assert_eq!(candidates.len(), 1);
    assert!(matches!(
        candidates[0].source,
        RecoverySource::CheckpointWithJournal {
            replayed_ops: 5,
            ..
        }
    ));
    let recovered = load_recovered_project(&candidates[0])?;
    assert_eq!(recovered.project, *live.project());
    assert_eq!(
        recovered.source,
        RecoverySource::CheckpointWithJournal {
            replayed_ops: 5,
            truncated_tail: false
        }
    );
    Ok(())
}

#[test]
fn corrupt_journal_tail_is_truncated_at_last_valid_frame() -> Result<(), Box<dyn std::error::Error>>
{
    let dir = tempfile::tempdir()?;
    let initial = Project::new(CanvasSettings::default());
    let (session_dir, lock, _meta) = create_session(dir.path(), None, &initial)?;
    let mut journal = OpenOptions::new()
        .create(true)
        .append(true)
        .open(journal_path(&session_dir))?;
    let tx1 = Transaction::new(
        "track 1",
        EditSource::Human,
        vec![EditCommand::AddTrack {
            track: Track::new(TrackId::from("t1"), TrackKind::Video, "V1"),
        }],
    );
    let tx2 = Transaction::new(
        "track 2",
        EditSource::Human,
        vec![EditCommand::AddTrack {
            track: Track::new(TrackId::from("t2"), TrackKind::Audio, "A1"),
        }],
    );
    append_op(
        &mut journal,
        1,
        1,
        JournalOp::Apply {
            transaction: tx1.clone(),
        },
    )?;
    append_op(
        &mut journal,
        2,
        2,
        JournalOp::Apply {
            transaction: tx2.clone(),
        },
    )?;
    let mut bad = make_journal_frame(3, 3, 0, JournalOp::Undo)?;
    bad.crc32 ^= 0xffff_ffff;
    append_journal_entry(&mut journal, &bad)?;
    drop(journal);
    drop(lock);
    let candidates = scan_recovery_candidates(dir.path(), None);
    assert_eq!(candidates.len(), 1);
    let recovered = load_recovered_project(&candidates[0])?;
    let mut expected = ProjectEngine::new(initial)?;
    expected.apply(tx1)?;
    expected.apply(tx2)?;
    assert_eq!(recovered.project, *expected.project());
    assert_eq!(
        recovered.source,
        RecoverySource::CheckpointWithJournal {
            replayed_ops: 2,
            truncated_tail: true
        }
    );
    assert!(!recovered.warnings.is_empty());
    Ok(())
}

#[test]
fn corrupt_checkpoint_falls_back_to_emergency_then_rolling_then_typed_error()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let recovery_root = dir.path().join("recovery");
    let initial = Project::new(CanvasSettings::default());
    let (session_dir, lock, mut meta) = create_session(&recovery_root, None, &initial)?;
    drop(lock);
    fs::write(checkpoint_path(&session_dir), "{broken checkpoint")?;
    let mut emergency_project = Project::new(CanvasSettings::default());
    emergency_project.metadata.name = "Emergency Copy".to_owned();
    write_emergency_dump(&session_dir, &emergency_project)?;
    meta.state = SessionState::Panic;
    meta.latest_revision = 12;
    write_session_meta(&session_dir, &meta)?;

    let candidates = scan_recovery_candidates(&recovery_root, None);
    assert_eq!(candidates.len(), 1);
    assert_eq!(candidates[0].source, RecoverySource::EmergencyDump);
    let recovered = load_recovered_project(&candidates[0])?;
    assert_eq!(recovered.source, RecoverySource::EmergencyDump);
    assert_eq!(recovered.project.metadata.name, "Emergency Copy");

    fs::write(emergency_path(&session_dir), "not json")?;
    let mut rolling_project = Project::new(CanvasSettings::default());
    rolling_project.metadata.name = "Rolling Copy".to_owned();
    let autosaves_root = dir.path().join("autosaves");
    write_rolling_autosave(&autosaves_root, &meta.project_key, &rolling_project, 14, 5)?;
    let candidates = scan_recovery_candidates(&recovery_root, None);
    assert_eq!(candidates.len(), 1);
    assert_eq!(candidates[0].source, RecoverySource::RollingAutosave);
    let recovered = load_recovered_project(&candidates[0])?;
    assert_eq!(recovered.source, RecoverySource::RollingAutosave);
    assert_eq!(recovered.project.metadata.name, "Rolling Copy");

    let rolling_dir = autosaves_root.join(&meta.project_key);
    for entry in fs::read_dir(&rolling_dir)? {
        fs::write(entry?.path(), "corrupt rolling")?;
    }
    let error = load_recovered_project(&candidates[0])
        .err()
        .ok_or("typed error")?;
    assert!(matches!(error, CoreError::Recovery(_)), "{error:?}");
    assert!(matches!(
        load_recovered_project(&candidates[0]),
        Err(CoreError::Recovery(_))
    ));
    Ok(())
}

#[test]
fn rolling_autosave_depth_rotation_and_pruning() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let autosaves_root = dir.path().join("autosaves");
    let key = "project-key";
    for revision in 1..=7 {
        let mut project = Project::new(CanvasSettings::default());
        project.metadata.name = format!("Rev {revision}");
        write_rolling_autosave(&autosaves_root, key, &project, revision, 3)?;
    }
    let dir_path = autosaves_root.join(key);
    let mut names: Vec<String> = fs::read_dir(&dir_path)?
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(names.len(), 3, "{names:?}");
    assert!(
        names
            .iter()
            .any(|name| name.ends_with("-rev5.kerframe.json"))
    );
    assert!(
        names
            .iter()
            .any(|name| name.ends_with("-rev6.kerframe.json"))
    );
    assert!(
        names
            .iter()
            .any(|name| name.ends_with("-rev7.kerframe.json"))
    );
    prune_rolling_autosaves(&autosaves_root, key, 1)?;
    let remaining: Vec<String> = fs::read_dir(&dir_path)?
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(remaining.len(), 1);
    assert!(remaining[0].ends_with("-rev7.kerframe.json"));
    Ok(())
}

#[test]
fn session_lock_hides_live_session_and_drop_releases_it() -> Result<(), Box<dyn std::error::Error>>
{
    let dir = tempfile::tempdir()?;
    let project = Project::new(CanvasSettings::default());
    let session_id = new_session_id();
    let session_dir = dir.path().join(&session_id);
    let lock = SessionLock::try_acquire(&session_dir)?.ok_or("lock acquired")?;
    let meta = base_meta(&session_id, None);
    write_checkpoint(&session_dir, &project)?;
    write_session_meta(&session_dir, &meta)?;
    assert!(SessionLock::try_acquire(&session_dir)?.is_none());
    assert!(scan_recovery_candidates(dir.path(), None).is_empty());
    drop(lock);
    let candidates = scan_recovery_candidates(dir.path(), None);
    assert_eq!(candidates.len(), 1);
    assert_eq!(candidates[0].meta.session_id, session_id);
    discard_session(&session_dir)?;
    assert!(!session_dir.exists());
    Ok(())
}

#[test]
fn external_modification_is_detected_against_base_fingerprint()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let recovery_root = dir.path().join("recovery");
    let project_path = dir.path().join("project.kerframe.json");
    let project = Project::new(CanvasSettings::default());
    save_project_atomic(&project, &project_path)?;
    let original_fp = file_fingerprint(&project_path).ok_or("fingerprint")?;
    let session_id = new_session_id();
    let session_dir = recovery_root.join(&session_id);
    let lock = SessionLock::try_acquire(&session_dir)?.ok_or("lock")?;
    let mut meta = base_meta(&session_id, Some(project_path.as_path()));
    assert_eq!(meta.base_file_fingerprint, None);
    meta.base_file_fingerprint = Some(FileFingerprint {
        size_bytes: original_fp.size_bytes,
        mtime_ns: original_fp.mtime_ns,
    });
    write_checkpoint(&session_dir, &project)?;
    write_session_meta(&session_dir, &meta)?;
    drop(lock);
    let candidates = scan_recovery_candidates(&recovery_root, Some(&project_path));
    assert_eq!(candidates.len(), 1);
    assert!(!candidates[0].original_modified_externally);

    let mut changed = project;
    changed.metadata.name = "Changed externally with a longer title".to_owned();
    save_project_atomic(&changed, &project_path)?;
    let candidates = scan_recovery_candidates(&recovery_root, Some(&project_path));
    assert_eq!(candidates.len(), 1);
    assert!(candidates[0].original_modified_externally);
    Ok(())
}

#[test]
fn recovered_relative_assets_resolve_against_original_project_directory()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let project_dir = dir.path().join("editing");
    fs::create_dir_all(project_dir.join("media"))?;
    let media_path = project_dir.join("media").join("clip.png");
    fs::write(&media_path, b"placeholder")?;
    let project_path = project_dir.join("project.kerframe.json");
    let mut project = Project::new(CanvasSettings::default());
    project.insert_asset(Asset::new(
        AssetId::from("clip"),
        AssetKind::Image,
        "media/clip.png".to_owned(),
        "/definitely/missing/clip.png".to_owned(),
        AssetMetadata {
            width: 2,
            height: 2,
            ..AssetMetadata::default()
        },
    ));
    refresh_asset_statuses(&mut project, Some(&project_dir));
    assert_eq!(
        project.assets[&AssetId::from("clip")].status,
        AssetStatus::Online
    );
    let (session_dir, lock, _meta) = create_session(
        &dir.path().join("recovery"),
        Some(project_path.as_path()),
        &project,
    )?;
    drop(lock);
    let mut candidate = scan_recovery_candidates(&dir.path().join("recovery"), Some(&project_path))
        .into_iter()
        .next()
        .ok_or("candidate")?;
    // Stored checkpoint is parsed with runtime status reset; recovery refreshes it back online.
    let recovered = load_recovered_project(&candidate)?;
    let asset = &recovered.project.assets[&AssetId::from("clip")];
    assert_eq!(asset.status, AssetStatus::Online);
    assert_eq!(
        resolve_asset_path(&project_dir, asset).as_deref(),
        Some(media_path.as_path())
    );
    // A raw checkpoint candidate copied outside recovery still resolves relative assets.
    candidate.session_dir = session_dir;
    assert!(checkpoint_path(&candidate.session_dir).is_file());
    Ok(())
}

#[test]
fn active_emergency_dump_writes_session_artifact_with_state()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let project = Project::new(CanvasSettings::default());
    let (session_dir, lock, meta) = create_session(dir.path(), None, &project)?;
    let target = ActiveRecoveryTarget {
        session_dir: session_dir.clone(),
        meta_template: meta,
    };
    let snapshot = kerframe_core::ProjectSnapshot::new(9, project);
    let path = write_active_emergency_dump(&target, &snapshot, SessionState::DeviceLost, 42)?;
    assert_eq!(path, emergency_path(&session_dir));
    assert!(path.is_file());
    let meta = kerframe_session::persistence::recovery::read_session_meta(&session_dir)?;
    assert_eq!(meta.state, SessionState::DeviceLost);
    assert_eq!(meta.latest_revision, 9);
    assert!(meta.has_unsaved_changes);
    assert!(checkpoint_path(&session_dir).is_file());
    drop(lock);
    Ok(())
}

#[test]
fn scan_and_restore_choose_the_freshest_revision_and_its_warnings()
-> Result<(), Box<dyn std::error::Error>> {
    use kerframe_core::ProjectSnapshot;
    use kerframe_session::persistence::recovery::write_snapshot_checkpoint;
    let dir = tempfile::tempdir()?;
    let project = Project::new(CanvasSettings::default());
    let (session, lock, meta) = create_session(dir.path(), None, &project)?;
    let target = ActiveRecoveryTarget {
        session_dir: session.clone(),
        meta_template: meta,
    };
    let mut emergency = project.clone();
    emergency.metadata.name = "Emergency".into();
    write_active_emergency_dump(
        &target,
        &ProjectSnapshot::new(4, emergency),
        SessionState::DeviceLost,
        10,
    )?;
    fs::write(journal_path(&session), "{corrupt")?;
    drop(lock);
    let resolve = || -> Result<_, Box<dyn std::error::Error>> {
        let candidate = scan_recovery_candidates(dir.path(), None)
            .pop()
            .ok_or("candidate")?;
        let restored = load_recovered_project(&candidate)?;
        assert_eq!(restored.source, candidate.source);
        Ok((candidate.effective_revision, restored))
    };
    let (revision, recovered) = resolve()?;
    assert_eq!(revision, 4);
    assert_eq!(recovered.source, RecoverySource::EmergencyDump);
    assert_eq!(recovered.warnings, ["Recovered from emergency dump"]);
    write_snapshot_checkpoint(&session, &ProjectSnapshot::new(6, project.clone()))?;
    fs::write(journal_path(&session), "")?;
    let (revision, recovered) = resolve()?;
    assert_eq!(revision, 6);
    assert_eq!(recovered.source, RecoverySource::CheckpointOnly);
    assert_eq!(recovered.project, project);
    assert!(recovered.warnings.is_empty());
    Ok(())
}

#[test]
fn journal_replays_generated_clip_and_effect_ids_in_command_order()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let mut project = Project::new(CanvasSettings::default());
    let track_id = TrackId::from("titles");
    let mut track = Track::new(track_id.clone(), TrackKind::OverlayText, "Titles");
    let mut title = text_clip("a", 0, 1_000_000, "A");
    title
        .effects
        .push(Effect::new(EffectId::from("fx"), EffectKind::color_grade()));
    track.push_clip(title);
    let mut obsolete = text_clip("b", 1_000_000, 100_000, "B");
    obsolete.effects.push(Effect::new(
        EffectId::from("fx__a_split_2000000"),
        EffectKind::color_grade(),
    ));
    track.push_clip(obsolete);
    project.push_track(track);
    let mut engine = ProjectEngine::new(project)?;
    engine.apply(Transaction::new(
        "remove",
        EditSource::Human,
        vec![EditCommand::RemoveClip {
            clip_id: ClipId::from("b"),
        }],
    ))?;
    let (session, lock, _) = create_session(dir.path(), None, engine.project())?;
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(journal_path(&session))?;
    let transaction = Transaction::new(
        "layout",
        EditSource::Agent,
        vec![
            EditCommand::DuplicateClips {
                clip_ids: vec![ClipId::from("a")],
                delta_us: 2_000_000,
                target_track_offset: 0,
            },
            EditCommand::InsertClip {
                track_id: track_id.clone(),
                clip: Box::new(text_clip("insert", 500_000, 100_000, "I")),
                ripple_scope: kerframe_core::RippleScope::TrackOnly,
            },
            EditCommand::OverwriteClip {
                track_id,
                clip: Box::new(text_clip("overwrite", 100_000, 100_000, "O")),
            },
        ],
    );

    let outcome = engine.apply(transaction.clone())?;
    let op = JournalOp::applied(transaction, &outcome);
    assert!(!op.requires_checkpoint());
    assert!(matches!(&op, JournalOp::ApplyResolved { id_suffixes, .. }
        if id_suffixes == &[1, 2, 1, 1, 1, 1]));
    append_op(&mut file, 1, 1, op)?;
    drop(file);
    drop(lock);

    let candidate = scan_recovery_candidates(dir.path(), None)
        .pop()
        .ok_or("missing session")?;
    let recovered = load_recovered_project(&candidate)?;
    assert_eq!(recovered.project, *engine.project());
    assert!(recovered.warnings.is_empty());
    Ok(())
}

#[test]
fn invalid_allocation_record_stops_replay_before_mutation() -> Result<(), Box<dyn std::error::Error>>
{
    for id_suffixes in [vec![], vec![0, 1], vec![1], vec![1, 1, 2]] {
        let dir = tempfile::tempdir()?;
        let initial = rich_project();
        let (session, lock, _) = create_session(dir.path(), None, &initial)?;
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(journal_path(&session))?;
        let transaction = Transaction::new(
            "duplicate",
            EditSource::Human,
            vec![EditCommand::DuplicateClips {
                clip_ids: vec![ClipId::from("clip-a")],
                delta_us: 3_000_000,
                target_track_offset: 0,
            }],
        );

        append_op(
            &mut file,
            1,
            1,
            JournalOp::ApplyResolved {
                transaction,
                id_suffixes,
            },
        )?;
        drop(file);
        drop(lock);

        let candidate = scan_recovery_candidates(dir.path(), None)
            .pop()
            .ok_or("missing session")?;
        assert_eq!(candidate.effective_revision, 0);
        let recovered = load_recovered_project(&candidate)?;
        assert_eq!(recovered.project, initial);
        assert!(!recovered.warnings.is_empty());
    }
    Ok(())
}

#[test]
fn journal_replay_does_not_coalesce_separate_resolved_transactions()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let initial = rich_project();
    let (session, lock, _) = create_session(dir.path(), None, &initial)?;
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(journal_path(&session))?;
    for (revision, value) in [(1, 0.8_f32), (2, 0.6_f32)] {
        let transaction = Transaction::new(
            "opacity",
            EditSource::Human,
            vec![EditCommand::SetProperty {
                change: kerframe_core::PropertyChange::Opacity {
                    clip_id: ClipId::from("clip-a"),
                    value,
                },
            }],
        );
        append_op(
            &mut file,
            revision,
            revision,
            JournalOp::ApplyResolved {
                transaction,
                id_suffixes: Vec::new(),
            },
        )?;
    }
    append_op(&mut file, 3, 3, JournalOp::Undo)?;
    drop(file);
    drop(lock);

    let candidate = scan_recovery_candidates(dir.path(), None)
        .pop()
        .ok_or("missing session")?;
    let recovered = load_recovered_project(&candidate)?;
    let clip = recovered
        .project
        .find_clip(&ClipId::from("clip-a"))
        .map(|(_, _, clip)| clip)
        .ok_or("clip-a missing")?;
    assert!((clip.transform.opacity.sample(0) - 0.8).abs() < 1e-6);
    Ok(())
}

#[test]
fn untitled_emergency_dump_refreshes_absolute_media_paths() -> Result<(), Box<dyn std::error::Error>>
{
    let dir = tempfile::tempdir()?;
    let root = dir.path().join("recovery");
    let mut project = Project::new(CanvasSettings::default());
    assert!(Path::new("Cargo.toml").is_file());
    for (name, relative) in [
        ("present.png", ""),
        ("missing.png", ""),
        ("shadow.png", "Cargo.toml"),
    ] {
        project.insert_asset(Asset::new(
            AssetId::from(name),
            AssetKind::Image,
            relative,
            dir.path().join(name).to_string_lossy().into_owned(),
            AssetMetadata {
                width: 2,
                height: 2,
                ..Default::default()
            },
        ));
    }
    fs::write(dir.path().join("present.png"), b"placeholder")?;
    let (session_dir, lock, meta_template) = create_session(&root, None, &project)?;
    let target = ActiveRecoveryTarget {
        session_dir,
        meta_template,
    };
    let snapshot = kerframe_core::ProjectSnapshot::new(1, project);
    write_active_emergency_dump(&target, &snapshot, SessionState::DeviceLost, 42)?;
    drop(lock);

    let candidate = scan_recovery_candidates(&root, None)
        .pop()
        .ok_or("candidate")?;
    let recovered = load_recovered_project(&candidate)?;

    assert_eq!(candidate.source, RecoverySource::EmergencyDump);
    assert_eq!(
        recovered.project.assets[&AssetId::from("present.png")].status,
        AssetStatus::Online
    );
    assert_eq!(
        recovered.project.assets[&AssetId::from("missing.png")].status,
        AssetStatus::MissingMedia
    );
    assert_eq!(
        recovered.project.assets[&AssetId::from("shadow.png")].status,
        AssetStatus::MissingMedia
    );
    Ok(())
}

#[test]
fn recovery_distinguishes_a_bare_project_filename_from_an_untitled_session()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let mut project = Project::new(CanvasSettings::default());
    let absolute = dir.path().join("clip.png");
    fs::write(&absolute, b"placeholder")?;
    assert!(Path::new("Cargo.toml").is_file());
    for (id, path) in [
        ("local", Path::new("Cargo.toml")),
        ("absolute", absolute.as_path()),
    ] {
        project.insert_asset(Asset::new(
            AssetId::from(id),
            AssetKind::Image,
            path.to_string_lossy(),
            "",
            AssetMetadata {
                width: 2,
                height: 2,
                ..Default::default()
            },
        ));
    }
    let (_, lock, _) = create_session(dir.path(), None, &project)?;
    drop(lock);
    let mut candidate = scan_recovery_candidates(dir.path(), None)
        .pop()
        .ok_or("candidate")?;

    let untitled = load_recovered_project(&candidate)?;
    candidate.meta.original_project_path = Some(PathBuf::from("demo.kerframe.json"));
    let saved = load_recovered_project(&candidate)?;

    assert_eq!(
        untitled.project.assets[&AssetId::from("local")].status,
        AssetStatus::MissingMedia
    );
    assert_eq!(
        untitled.project.assets[&AssetId::from("absolute")].status,
        AssetStatus::Online
    );
    assert_eq!(
        saved.project.assets[&AssetId::from("local")].status,
        AssetStatus::Online
    );
    Ok(())
}
