//! Crash recovery modal state and autosave settings.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use iced::futures::StreamExt;
use kerframe_core::{ArcSwapOption, CanvasSettings, Project};
use kerframe_session::persistence::recovery::{
    RECOVERY_SCHEMA_VERSION, RecoveryMeta, SessionLock, file_fingerprint, normalize_project_path,
    project_key_for_path, unix_now_s, write_checkpoint, write_session_meta,
};
use kerframe_session::{
    SessionState, load_project_file, save_project_atomic, scan_recovery_candidates,
};

use super::super::{
    Action, App, DestructiveIntent, EditorOptions, Message, SaveState, UnsavedDecision,
};
use crate::modals::settings::{SettingsField, SettingsMessage};
use kerframe_core::export::{EncoderInfo, EncoderKind};
use kerframe_core::settings::AppSettings as Settings;
use kerframe_design::theme::ThemeRegistry;

fn finish_io(app: &mut App, message: Message) -> Result<(), Box<dyn std::error::Error>> {
    let task = app.update(message);
    let mut stream = iced_runtime::task::into_stream(task).ok_or("missing I/O task")?;
    tokio::runtime::Builder::new_current_thread()
        .build()?
        .block_on(async {
            while let Some(action) = stream.next().await {
                if let iced_runtime::Action::Output(message) = action {
                    let _ = app.update(message);
                }
            }
        });
    Ok(())
}

fn app_with_original(project: &Project, path: &Path) -> Result<App, Box<dyn std::error::Error>> {
    let app = App::try_from_editor_options(
        EditorOptions {
            project: project.clone(),
            project_dir: Some(path.parent().unwrap_or(Path::new(".")).to_path_buf()),
            project_path: Some(path.to_path_buf()),
            playback: None,
            playback_error: Some("test audio disabled".to_owned()),
        },
        Settings::default(),
        ThemeRegistry::builtin(),
    )?;
    Ok(app)
}

fn write_crash_session(
    recovery_root: &Path,
    original_path: &Path,
    project: &Project,
) -> Result<PathBuf, Box<dyn std::error::Error>> {
    let session_id = format!("crashed-{}", project.metadata.name);
    let dir = recovery_root.join(session_id.replace(' ', "-"));
    let lock = SessionLock::try_acquire(&dir)?.ok_or("crash session lock busy")?;
    let meta = RecoveryMeta {
        schema_version: RECOVERY_SCHEMA_VERSION,
        session_id,
        project_key: project_key_for_path(Some(original_path)),
        original_project_path: Some(normalize_project_path(original_path)),
        project_name: project.metadata.name.clone(),
        base_file_fingerprint: file_fingerprint(original_path),
        checkpoint_revision: 0,
        latest_revision: 1,
        has_unsaved_changes: true,
        created_at_unix_s: unix_now_s(),
        updated_at_unix_s: unix_now_s(),
        state: SessionState::Active,
    };
    write_checkpoint(&dir, project)?;
    write_session_meta(&dir, &meta)?;
    drop(lock);
    Ok(dir)
}

#[test]
fn recover_transitions_to_recovered_guards_unsaved_and_saves_explicitly()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let recovery_root = dir.path().join("recovery");
    let original_path = dir.path().canonicalize()?.join("project.kerframe.json");
    let mut original = Project::new(CanvasSettings::default());
    original.metadata.name = "Original".to_owned();
    save_project_atomic(&original, &original_path)?;
    let mut recovered = Project::new(CanvasSettings::default());
    recovered.metadata.name = "Recovered".to_owned();
    let crash_dir = write_crash_session(&recovery_root, &original_path, &recovered)?;

    let mut app = app_with_original(&original, &original_path)?;
    app.autosave_target = Arc::new(ArcSwapOption::empty());
    let _service = app
        .enable_autosave_paths(recovery_root, dir.path().join("autosaves"))
        .ok_or("autosave service")?;
    app.initialize_recovery_state(scan_recovery_candidates(
        app.recovery_root.as_deref().ok_or("recovery root")?,
        app.project_path(),
    ));
    assert!(app.recovery_prompt.is_some(), "crash candidate must prompt");
    assert_eq!(app.save_state(), SaveState::Saved);

    app.startup_project_path = Some(dir.path().join("previous.kerframe.json"));
    finish_io(&mut app, Message::RecoveryRecover(0))?;
    assert!(app.startup_project_path.is_none());
    assert!(app.recovery_prompt.is_none());
    assert_eq!(app.save_state(), SaveState::Recovered);
    assert!(app.is_project_dirty());
    assert_eq!(app.snapshot().project().metadata.name, "Recovered");
    assert_eq!(app.project_path(), Some(original_path.as_path()));
    assert_eq!(
        load_project_file(&original_path)?.metadata.name,
        "Original",
        "Recover must never touch the user's project file"
    );

    // The new session becomes durable before the crashed session is removed.
    let handle = app.autosave.clone().ok_or("autosave handle")?;
    assert!(handle.mark_clean_and_close(std::time::Duration::from_secs(2)));
    assert!(!crash_dir.exists(), "superseded crashed session is removed");

    // Recovered is dirty for the Unsaved guard.
    let _ = app.update(Message::NewProject);
    assert_eq!(app.unsaved_prompt(), Some(&DestructiveIntent::NewProject));
    let _ = app.update(Message::UnsavedDecision(UnsavedDecision::Cancel));
    assert!(app.is_project_dirty());

    let _ = app.start_save_to_path(original_path.clone(), None);
    let token = app.save_generation;
    let revision = app.snapshot().revision();
    let saved = Box::new(app.snapshot().project().clone());
    save_project_atomic(&saved, &original_path)?;
    let _ = app.update(Message::SaveFinished {
        token,
        path: original_path.clone(),
        revision,
        project: saved,
        result: Ok(()),
    });
    assert_eq!(app.save_state(), SaveState::Saved);
    assert!(!app.is_project_dirty());
    assert_eq!(
        load_project_file(&original_path)?.metadata.name,
        "Recovered"
    );
    app.flush_autosave_and_close();
    Ok(())
}

#[test]
fn discard_removes_session_and_loads_original_saved() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let recovery_root = dir.path().join("recovery");
    let original_path = dir.path().join("project.kerframe.json");
    let mut original = Project::new(CanvasSettings::default());
    original.metadata.name = "Original".to_owned();
    save_project_atomic(&original, &original_path)?;
    let mut crashed = Project::new(CanvasSettings::default());
    crashed.metadata.name = "Crashed Copy".to_owned();
    let crash_dir = write_crash_session(&recovery_root, &original_path, &crashed)?;

    let mut app = app_with_original(&crashed, &original_path)?;
    app.autosave_target = Arc::new(ArcSwapOption::empty());
    let _service = app
        .enable_autosave_paths(recovery_root, dir.path().join("autosaves"))
        .ok_or("autosave service")?;
    app.initialize_recovery_state(scan_recovery_candidates(
        app.recovery_root.as_deref().ok_or("recovery root")?,
        app.project_path(),
    ));
    assert!(app.recovery_prompt.is_some());
    finish_io(&mut app, Message::RecoveryDiscard(0))?;
    assert!(app.recovery_prompt.is_none());
    assert!(!crash_dir.exists());
    assert_eq!(app.snapshot().project().metadata.name, "Original");
    assert_eq!(app.save_state(), SaveState::Saved);
    assert!(!app.is_project_dirty());
    assert_eq!(app.project_path(), Some(original_path.as_path()));
    app.flush_autosave_and_close();
    Ok(())
}

#[test]
fn escape_does_not_discard_recovery_session() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let recovery_root = dir.path().join("recovery");
    let original_path = dir.path().join("project.kerframe.json");
    let original = Project::new(CanvasSettings::default());
    save_project_atomic(&original, &original_path)?;
    let mut crashed = Project::new(CanvasSettings::default());
    crashed.metadata.name = "Don't Drop Me".to_owned();
    let crash_dir = write_crash_session(&recovery_root, &original_path, &crashed)?;

    let mut app = app_with_original(&original, &original_path)?;
    app.autosave_target = Arc::new(ArcSwapOption::empty());
    let _service = app
        .enable_autosave_paths(recovery_root, dir.path().join("autosaves"))
        .ok_or("autosave service")?;
    app.initialize_recovery_state(scan_recovery_candidates(
        app.recovery_root.as_deref().ok_or("recovery root")?,
        app.project_path(),
    ));
    assert!(app.recovery_prompt.is_some());
    let _ = app.update(Message::Action(Action::Close));
    assert!(
        app.recovery_prompt.is_some(),
        "Escape must keep the modal open"
    );
    assert!(crash_dir.exists(), "Escape must not discard recovery data");
    assert_eq!(app.snapshot().project().metadata.name, "Untitled");
    app.flush_autosave_and_close();
    Ok(())
}

#[test]
fn settings_general_validates_and_persists_autosave_controls_immediately()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let settings_path = dir.path().join("settings.json");
    let mut app = App::try_from_editor_options(
        EditorOptions {
            project: Project::new(CanvasSettings::default()),
            project_dir: None,
            project_path: None,
            playback: None,
            playback_error: Some("test audio disabled".to_owned()),
        },
        Settings::default(),
        ThemeRegistry::builtin(),
    )?;
    app.autosave_target = Arc::new(ArcSwapOption::empty());
    app.enable_persistence_paths(Some(settings_path.clone()), None);
    let _service = app
        .enable_autosave_paths(dir.path().join("recovery"), dir.path().join("autosaves"))
        .ok_or("autosave service")?;
    let _ = app.update(Message::Settings(SettingsMessage::Open));

    let _ = app.update(Message::Settings(SettingsMessage::TextChanged(
        SettingsField::AutosaveInterval,
        "4".to_owned(),
    )));
    assert!(
        app.settings_modal_state()
            .is_some_and(|state| state.error(SettingsField::AutosaveInterval).is_some())
    );
    assert_eq!(app.settings().general.autosave_interval_s, 60);

    let _ = app.update(Message::Settings(SettingsMessage::TextChanged(
        SettingsField::AutosaveInterval,
        "15".to_owned(),
    )));
    assert!(
        app.settings_modal_state()
            .is_some_and(|state| state.error(SettingsField::AutosaveInterval).is_none())
    );
    assert_eq!(app.settings().general.autosave_interval_s, 15);

    let _ = app.update(Message::Settings(SettingsMessage::TextChanged(
        SettingsField::AutosaveDepth,
        "0".to_owned(),
    )));
    assert!(
        app.settings_modal_state()
            .is_some_and(|state| state.error(SettingsField::AutosaveDepth).is_some())
    );
    assert_eq!(app.settings().general.autosave_depth, 10);

    let _ = app.update(Message::Settings(SettingsMessage::TextChanged(
        SettingsField::AutosaveDepth,
        "3".to_owned(),
    )));
    assert_eq!(app.settings().general.autosave_depth, 3);
    let writer = app.settings_writer.clone().ok_or("settings writer")?;
    assert!(writer.wait_idle(std::time::Duration::from_secs(2)));
    let persisted = kerframe_session::settings_io::load_from(&settings_path)?;
    assert_eq!(persisted.general.autosave_interval_s, 15);
    assert_eq!(persisted.general.autosave_depth, 3);
    app.flush_autosave_and_close();
    Ok(())
}

#[test]
fn untitled_edits_are_recoverable_after_startup_and_welcome_discard()
-> Result<(), Box<dyn std::error::Error>> {
    use kerframe_core::{EditCommand, EditSource, Track, TrackId, TrackKind, Transaction};
    for decision in [
        None,
        Some(Message::RecoveryDiscard(0)),
        Some(Message::RecoveryDiscardAll),
    ] {
        let dir = tempfile::tempdir()?;
        let root = dir.path().join("recovery");
        let project = Project::new(CanvasSettings::default());
        let original = dir.path().join("other.kerframe.json");
        if decision.is_some() {
            save_project_atomic(&project, &original)?;
            write_crash_session(&root, &original, &project)?;
        }
        let mut app = App::from_settings(Settings::default(), ThemeRegistry::builtin());
        app.autosave_target = Arc::new(ArcSwapOption::empty());
        let service = app
            .enable_autosave_paths(root.clone(), dir.path().join("autosaves"))
            .ok_or("service")?;
        app.initialize_recovery_state(scan_recovery_candidates(&root, None));
        if let Some(message) = decision {
            finish_io(&mut app, message)?;
            assert!(app.show_welcome());
        }
        assert!(app.project_path().is_none());
        let _ = app.update(Message::DismissWelcome);
        app.apply_transaction(Transaction::new(
            "Track",
            EditSource::Human,
            vec![EditCommand::AddTrack {
                track: Track::new(TrackId::from("new"), TrackKind::Video, "New"),
            }],
        ))?;
        service.shutdown_thread();
        let candidates = scan_recovery_candidates(&root, None);
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].meta.original_project_path, None);
        let recovered = kerframe_session::load_recovered_project(&candidates[0])?;
        assert_eq!(&recovered.project, app.snapshot().project());
    }
    Ok(())
}

#[test]
fn close_during_open_recovery_allows_unsaved_cancel() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().join("recovery");
    let project = Project::new(CanvasSettings::default());
    let other = dir.path().join("other.kerframe.json");
    let session = write_crash_session(&root, &other, &project)?;
    let mut app = app_with_original(&project, &dir.path().join("current.kerframe.json"))?;
    app.recovery_root = Some(root);
    app.recovered = true;
    let _ = app.update(Message::OpenRecent(other));
    finish_io(
        &mut app,
        Message::UnsavedDecision(UnsavedDecision::DontSave),
    )?;
    assert!(app.recovery_prompt.is_some());
    let _ = app.update(Message::CloseRequested);
    assert_eq!(app.unsaved_prompt(), Some(&DestructiveIntent::CloseWindow));
    let _ = app.update(Message::UnsavedDecision(UnsavedDecision::Cancel));
    assert!(app.unsaved_prompt().is_none());
    assert!(app.recovery_prompt.is_none());
    assert!(app.is_project_dirty());
    assert!(session.exists());
    Ok(())
}

#[test]
fn cached_encoders_arrive_while_recovery_is_open() -> Result<(), Box<dyn std::error::Error>> {
    let mut app = App::from_settings(Settings::default(), ThemeRegistry::builtin());
    app.recovery_prompt = Some(crate::app::RecoveryPromptState {
        candidates: Vec::new(),
        requested_path: None,
    });
    app.hud.probing = true;
    let encoder = EncoderInfo {
        id: "libx264".into(),
        codec: "h264".into(),
        kind: EncoderKind::Software,
        available: true,
        reason: None,
        measured_ms: None,
        capabilities: Default::default(),
    };

    let _ = app.update(Message::Settings(SettingsMessage::CodecProbesFinished(Ok(
        vec![encoder],
    ))));

    assert!(app.recovery_prompt.is_some());
    assert_eq!(app.encoders.first().ok_or("missing encoder")?.id, "libx264");
    assert!(!app.hud.probing);
    app.recovery_prompt = None;
    let _ = app.open_settings();
    let state = app.settings_modal_state().ok_or("settings")?;
    assert!(!state.probes_running);
    assert_eq!(state.codec_probes.len(), 1);
    Ok(())
}

#[test]
fn reopening_settings_tracks_inflight_and_failed_probes() -> Result<(), Box<dyn std::error::Error>>
{
    let mut app = App::from_settings(Settings::default(), ThemeRegistry::builtin());
    let _ = app.open_settings();
    app.close_settings();
    let _ = app.open_settings();

    assert!(app.settings_modal_state().ok_or("settings")?.probes_running);
    let _ = app.update(Message::Settings(SettingsMessage::CodecProbesFinished(
        Err("failed".into()),
    )));

    assert!(!app.settings_modal_state().ok_or("settings")?.probes_running);
    assert!(!app.hud.probing);
    let _ = app.update(Message::Settings(SettingsMessage::RerunCodecProbes));
    assert!(app.hud.probing);
    Ok(())
}
