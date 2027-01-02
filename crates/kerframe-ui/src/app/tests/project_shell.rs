//! Project file shell, unsaved guard, layout persistence, drag-and-drop
//! import, media bins/relink, match-first-clip and still-frame UI wiring.

use crate::test_support::gpu_test_guard;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use kerframe_core::settings::{MatchFirstClipPolicy, StartupBehavior};
use kerframe_core::{
    Asset, AssetId, AssetKind, AssetMetadata, AssetStatus, AudioStreamInfo, CanvasSettings,
    EditCommand, EditSource, Project, Rational, Track, TrackId, TrackKind, Transaction,
};

use crate::app::importing::canvas_summary;
use crate::app::{
    App, AspectPreset, DestructiveIntent, EditorOptions, Message, PanelKind, ProjectSettingsField,
    SplitterKind, UnsavedDecision,
};
use crate::panes::browser::media_panel::plan_relink;
use crate::protocol::ui_layout::{InspectorTab, LeftTab, UiLayout};
use kerframe_core::settings::AppSettings as Settings;
use kerframe_design::theme::ThemeRegistry;
use kerframe_session::importing::{PreparedImport, parse_ass, parse_srt, prepare_import};

const PNG_2X2: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00, 0x02, 0x08, 0x02, 0x00, 0x00, 0x00, 0xfd, 0xd4, 0x9a,
    0x73, 0x00, 0x00, 0x00, 0x11, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0xf8, 0xcf, 0xc0, 0xc0,
    0xf0, 0x1f, 0x8c, 0x80, 0x18, 0x00, 0x1d, 0xf0, 0x03, 0xfd, 0xd3, 0xd0, 0x7d, 0x26, 0x00, 0x00,
    0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
];

fn app_with(
    project: Project,
    settings: Settings,
    project_path: Option<PathBuf>,
    project_dir: Option<PathBuf>,
) -> App {
    App::try_from_editor_options(
        EditorOptions {
            project,
            project_dir,
            project_path,
            playback: None,
            playback_error: Some("test audio disabled".to_owned()),
        },
        settings,
        ThemeRegistry::builtin(),
    )
    .unwrap()
}

fn blank_app() -> App {
    let mut settings = Settings::default();
    settings.general.startup = StartupBehavior::Welcome;
    app_with(
        Project::new(CanvasSettings::default()),
        settings,
        None,
        None,
    )
}

fn dirty_app() -> App {
    let mut app = blank_app();
    app.apply_transaction(Transaction::new(
        "add lane",
        EditSource::Human,
        vec![EditCommand::AddTrack {
            track: Track::new(TrackId::from("t1"), TrackKind::Video, "V1"),
        }],
    ))
    .unwrap();
    assert!(app.is_project_dirty());
    app
}

fn project_with_asset(kind: AssetKind, id: &str, path: &str) -> Project {
    let mut project = Project::new(CanvasSettings::default());
    project.insert_asset(Asset {
        id: AssetId::from(id),
        kind,
        relative_path: path.to_owned(),
        fallback_absolute_path: path.to_owned(),
        status: AssetStatus::MissingMedia,
        metadata: if kind.is_visual() {
            AssetMetadata {
                width: 16,
                height: 16,
                duration_us: if kind == AssetKind::Video {
                    1_000_000
                } else {
                    0
                },
                ..AssetMetadata::default()
            }
        } else {
            AssetMetadata::default()
        },
    });
    project
}

#[test]
fn welcome_startup_and_explicit_cli_project() -> Result<(), Box<dyn std::error::Error>> {
    let mut settings = Settings::default();
    settings.general.startup = StartupBehavior::Welcome;
    let app = app_with(
        Project::new(CanvasSettings::default()),
        settings.clone(),
        None,
        None,
    );
    assert!(app.show_welcome());
    assert!(!app.is_project_dirty());

    settings.general.startup = StartupBehavior::LastProject;
    let app = app_with(
        Project::new(CanvasSettings::default()),
        settings.clone(),
        None,
        None,
    );
    assert!(app.show_welcome(), "no recents -> welcome");
    assert!(app.startup_project_path.is_none());

    let dir = tempfile::tempdir()?;
    let recent = dir.path().join("recent.kerframe.json");
    kerframe_session::save_project_atomic(&Project::new(CanvasSettings::default()), &recent)?;
    settings.record_recent_project(recent.clone(), 1);
    let app = app_with(
        Project::new(CanvasSettings::default()),
        settings.clone(),
        None,
        None,
    );
    assert_eq!(app.startup_project_path.as_deref(), Some(recent.as_path()));

    // An explicit CLI project ignores startup Welcome and starts clean at its path.
    let path = dir.path().join("cli.kerframe.json");
    let project = Project::new(CanvasSettings::default());
    kerframe_session::save_project_atomic(&project, &path)?;
    let mut app = app_with(
        project,
        settings,
        Some(path.clone()),
        Some(dir.path().to_path_buf()),
    );
    assert!(!app.show_welcome());
    assert_eq!(app.project_path(), Some(path.as_path()));
    assert!(!app.is_project_dirty());
    let _ = app.background_init_task();
    // Explicit startup must not auto-load a recent project.
    assert!(app.startup_project_path.is_none());
    Ok(())
}

#[test]
fn unsaved_guard_cancel_dont_save_and_save_failure_preserve_project()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("project.kerframe.json");
    let mut app = dirty_app();
    app.project_path = Some(path.clone());
    app.saved_project = Some(Project::new(CanvasSettings::default()));
    let revision = app.snapshot().revision();

    // Destructive actions are gated and Cancel leaves everything intact.
    let _ = app.update(Message::NewProject);
    assert_eq!(app.unsaved_prompt(), Some(&DestructiveIntent::NewProject));
    let _ = app.update(Message::UnsavedDecision(UnsavedDecision::Cancel));
    assert!(app.unsaved_prompt().is_none());
    assert_eq!(app.snapshot().revision(), revision);
    assert_eq!(app.project_path(), Some(path.as_path()));
    assert!(app.is_project_dirty());

    // Save error aborts the destructive intent without losing the project.
    let _ = app.update(Message::NewProject);
    let _ = app.update(Message::UnsavedDecision(UnsavedDecision::Save));
    let token = app.save_generation;
    assert_eq!(app.pending_destructive, Some(DestructiveIntent::NewProject));
    let saved_project = Box::new(app.snapshot().project().clone());
    let _ = app.update(Message::SaveFinished {
        token,
        path: path.clone(),
        revision,
        project: saved_project,
        result: Err("disk full".to_owned()),
    });
    assert!(app.unsaved_prompt().is_none());
    assert!(app.pending_destructive.is_none());
    assert_eq!(app.snapshot().revision(), revision);
    assert_eq!(app.snapshot().project().timeline.tracks.len(), 1);
    assert!(app.is_project_dirty());
    assert!(
        app.action_error()
            .is_some_and(|error| error.contains("Save failed"))
    );
    assert!(!path.exists(), "failed save never writes the target");

    // Don't Save continues with New Project.
    let _ = app.update(Message::NewProject);
    let _ = app.update(Message::UnsavedDecision(UnsavedDecision::DontSave));
    assert!(app.snapshot().project().timeline.tracks.is_empty());
    assert!(!app.is_project_dirty());
    assert!(app.project_path().is_none());
    Ok(())
}

#[test]
fn save_stale_completion_does_not_mark_newer_edits_saved_and_pending_continue_works()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("project.kerframe.json");
    let mut app = dirty_app();
    app.project_path = Some(path.clone());
    let old_project = app.snapshot().project().clone();
    let old_revision = app.snapshot().revision();

    // Save while more edits arrive: the delayed completion describes the older project.
    let _ = app.start_save_to_path(path.clone(), None);
    let token = app.save_generation;
    app.apply_transaction(Transaction::new(
        "add second lane",
        EditSource::Human,
        vec![EditCommand::AddTrack {
            track: Track::new(TrackId::from("t2"), TrackKind::Audio, "A1"),
        }],
    ))?;
    kerframe_session::save_project_atomic(&old_project, &path)?;
    let _ = app.update(Message::SaveFinished {
        token,
        path: path.clone(),
        revision: old_revision,
        project: Box::new(old_project),
        result: Ok(()),
    });
    assert_eq!(app.project_path(), Some(path.as_path()));
    assert!(
        app.is_project_dirty(),
        "newer edits must stay unsaved after an older save completes"
    );
    // A stale completion token is ignored entirely.
    let old_path = dir.path().join("stale.kerframe.json");
    let _ = app.update(Message::SaveFinished {
        token: token.saturating_sub(1),
        path: old_path,
        revision: old_revision,
        project: Box::new(Project::new(CanvasSettings::default())),
        result: Ok(()),
    });
    assert_eq!(app.project_path(), Some(path.as_path()));

    // Successful Save from the guard continues New Project only after completion.
    let _ = app.update(Message::NewProject);
    let _ = app.update(Message::UnsavedDecision(UnsavedDecision::Save));
    let token = app.save_generation;
    let saved_revision = app.snapshot().revision();
    let saved = Box::new(app.snapshot().project().clone());
    kerframe_session::save_project_atomic(&saved, &path)?;
    let _ = app.update(Message::SaveFinished {
        token,
        path,
        revision: saved_revision,
        project: saved,
        result: Ok(()),
    });
    assert!(app.snapshot().project().timeline.tracks.is_empty());
    assert!(!app.is_project_dirty());
    Ok(())
}

#[test]
fn open_cancel_error_recent_and_success_preserve_or_replace_project()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let good_path = dir.path().join("good.kerframe.json");
    let mut replacement = Project::new(CanvasSettings {
        width: 640,
        height: 360,
        fps: Rational::new(30, 1),
        ..CanvasSettings::default()
    });
    replacement.metadata.name = "Replacement".to_owned();
    kerframe_session::save_project_atomic(&replacement, &good_path)?;

    let settings_path = dir.path().join("settings.json");
    let mut app = dirty_app();
    app.enable_persistence_paths(Some(settings_path.clone()), None);
    app.settings_writer = Some(kerframe_session::persist::LatestFileWriter::new(
        settings_path.clone(),
        |settings: &Settings, path| {
            kerframe_session::settings_io::save_to(settings, path).map_err(|e| e.to_string())
        },
    ));

    // Don't Save then cancelling the Open dialog keeps the dirty project.
    let _ = app.update(Message::OpenProject);
    assert_eq!(app.unsaved_prompt(), Some(&DestructiveIntent::Open));
    let _ = app.update(Message::UnsavedDecision(UnsavedDecision::DontSave));
    let cancel_token = app.open_generation;
    let _ = app.update(Message::OpenPickFinished {
        token: cancel_token,
        path: None,
    });
    assert_eq!(app.snapshot().project().timeline.tracks.len(), 1);
    assert!(app.is_project_dirty());

    // Open failure keeps the project and its dirty state.
    let _ = app.update(Message::OpenProject);
    let _ = app.update(Message::UnsavedDecision(UnsavedDecision::DontSave));
    let token = app.open_generation;
    let bad_path = dir.path().join("broken.kerframe.json");
    let _ = app.update(Message::OpenFinished {
        token,
        path: bad_path,
        result: Err("broken JSON".to_owned()),
    });
    assert_eq!(app.snapshot().project().timeline.tracks.len(), 1);
    assert!(app.is_project_dirty());
    assert!(
        app.action_error()
            .is_some_and(|error| error.contains("Open failed"))
    );

    // Stale open responses are ignored.
    let stale_revision = app.snapshot().revision();
    let _ = app.update(Message::OpenFinished {
        token: token.saturating_sub(1),
        path: good_path.clone(),
        result: Ok(Box::new(replacement.clone())),
    });
    assert_eq!(app.snapshot().revision(), stale_revision);

    // Successful open replaces the project, clears dirty and records recent history.
    let _ = app.update(Message::OpenProject);
    let _ = app.update(Message::UnsavedDecision(UnsavedDecision::DontSave));
    let token = app.open_generation;
    let _ = app.update(Message::OpenFinished {
        token,
        path: good_path.clone(),
        result: Ok(Box::new(replacement)),
    });
    assert_eq!(app.snapshot().project().metadata.name, "Replacement");
    assert_eq!(app.project_path(), Some(good_path.as_path()));
    assert!(!app.is_project_dirty());
    assert!(!app.show_welcome());
    assert_eq!(
        app.settings()
            .recent_projects
            .first()
            .map(|entry| entry.path.clone()),
        Some(good_path.clone())
    );
    let writer = app.settings_writer.clone().unwrap();
    assert!(writer.wait_idle(Duration::from_secs(2)));
    let persisted = kerframe_session::settings_io::load_from(&settings_path)?;
    assert_eq!(
        persisted
            .recent_projects
            .first()
            .map(|entry| entry.path.clone()),
        Some(good_path.clone())
    );

    // Open Recent on a missing file reports an error and preserves the project.
    app.settings.remove_recent_project(&good_path);
    let _ = app.update(Message::OpenRecent(
        dir.path().join("missing.kerframe.json"),
    ));
    let token = app.open_generation;
    let _ = app.update(Message::OpenFinished {
        token,
        path: dir.path().join("missing.kerframe.json"),
        result: Err("not found".to_owned()),
    });
    assert_eq!(app.snapshot().project().metadata.name, "Replacement");
    assert!(app.action_error().is_some());
    Ok(())
}

#[test]
fn save_as_cancel_aborts_guarded_new_project() -> Result<(), Box<dyn std::error::Error>> {
    let mut app = dirty_app();
    let revision = app.snapshot().revision();
    let _ = app.update(Message::NewProject);
    let _ = app.update(Message::UnsavedDecision(UnsavedDecision::Save));
    assert!(app.pending_save_as_intent.is_some());
    let token = app.save_as_generation;
    let _ = app.update(Message::SavePickFinished { token, path: None });
    assert!(app.pending_save_as_intent.is_none());
    assert_eq!(app.snapshot().revision(), revision);
    assert!(app.is_project_dirty());
    assert!(app.project_path().is_none());

    // Stale picker results are ignored.
    let _ = app.update(Message::NewProject);
    let _ = app.update(Message::UnsavedDecision(UnsavedDecision::Save));
    let token = app.save_as_generation;
    let _ = app.update(Message::SavePickFinished {
        token: token.saturating_sub(1),
        path: Some(PathBuf::from("/tmp/x.kerframe.json")),
    });
    assert_eq!(app.snapshot().revision(), revision);
    Ok(())
}

#[test]
fn close_requested_uses_guard_and_cancel_keeps_window_project()
-> Result<(), Box<dyn std::error::Error>> {
    let mut app = dirty_app();
    let _ = app.update(Message::CloseRequested);
    assert_eq!(app.unsaved_prompt(), Some(&DestructiveIntent::CloseWindow));
    let _ = app.update(Message::UnsavedDecision(UnsavedDecision::Cancel));
    assert!(app.unsaved_prompt().is_none());
    assert!(app.is_project_dirty());
    assert_eq!(app.snapshot().project().timeline.tracks.len(), 1);
    let _ = app.update(Message::CloseRequested);
    assert_eq!(app.unsaved_prompt(), Some(&DestructiveIntent::CloseWindow));
    Ok(())
}

#[test]
fn project_settings_apply_and_validation_errors_keep_dialog()
-> Result<(), Box<dyn std::error::Error>> {
    let mut app = blank_app();
    let revision = app.snapshot().revision();
    let _ = app.update(Message::OpenProjectSettings);
    assert!(app.project_settings.is_some());
    let _ = app.update(Message::ProjectSettingsInput(
        ProjectSettingsField::Width,
        "641".to_owned(),
    ));
    let _ = app.update(Message::ApplyProjectSettings);
    assert_eq!(app.snapshot().revision(), revision);
    assert!(app.project_settings.is_some());
    assert!(app.action_error().is_some());

    let _ = app.update(Message::ProjectSettingsAspect(AspectPreset::Vertical9x16));
    let _ = app.update(Message::ProjectSettingsInput(
        ProjectSettingsField::FpsNum,
        "60".to_owned(),
    ));
    let _ = app.update(Message::ApplyProjectSettings);
    assert!(app.project_settings.is_none());
    assert_eq!(app.snapshot().project().canvas.width, 1080);
    assert_eq!(app.snapshot().project().canvas.height, 1920);
    assert_eq!(app.snapshot().project().canvas.fps, Rational::new(60, 1));
    assert!(app.can_undo());
    assert!(app.is_project_dirty());
    app.undo()?;
    assert_eq!(app.snapshot().project().canvas, CanvasSettings::default());
    let _ = app.update(Message::OpenProjectSettings);
    let _ = app.update(Message::CancelProjectSettings);
    assert!(app.project_settings.is_none());
    Ok(())
}

#[test]
fn layout_toggles_tabs_splitters_persist_without_project_changes()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let layout_path = dir.path().join("ui_layout.json");
    let settings_path = dir.path().join("settings.json");
    let mut app = blank_app();
    app.enable_persistence_paths(Some(settings_path), Some(layout_path.clone()));
    let revision = app.snapshot().revision();
    assert!(!app.is_project_dirty());
    let undo_depth = app.engine.undo_depth();
    let _ = app.update(Message::TogglePanel(PanelKind::Left));
    assert!(app.ui_layout().left_collapsed);
    let _ = app.update(Message::TogglePanel(PanelKind::Inspector));
    let _ = app.update(Message::TogglePanel(PanelKind::Timeline));
    let _ = app.update(Message::SetLeftTab(LeftTab::Media));
    let _ = app.update(Message::SetInspectorTab(InspectorTab::Audio));
    let _ = app.update(Message::SplitterCommitted(SplitterKind::LeftWidth, 355.0));
    let _ = app.update(Message::SplitterCommitted(
        SplitterKind::InspectorWidth,
        300.0,
    ));
    let _ = app.update(Message::SplitterCommitted(
        SplitterKind::TimelineHeight,
        280.0,
    ));
    assert_eq!(
        (
            app.ui_layout().left_width_px,
            app.ui_layout().inspector_width_px,
            app.ui_layout().timeline_height_px,
        ),
        (355.0, 300.0, 280.0)
    );
    assert_eq!(app.snapshot().revision(), revision);
    assert_eq!(app.engine.undo_depth(), undo_depth);
    assert!(!app.is_project_dirty());
    let writer = app.layout_writer.clone().unwrap();
    assert!(writer.wait_idle(Duration::from_secs(2)));
    let persisted = UiLayout::load_from(&layout_path)?;
    assert!(persisted.left_collapsed);
    assert!(persisted.inspector_collapsed);
    assert!(persisted.timeline_collapsed);
    assert_eq!(persisted.active_left_tab, LeftTab::Media);
    assert_eq!(persisted.active_inspector_tab, InspectorTab::Audio);
    assert_eq!(persisted.left_width_px, 355.0);
    Ok(())
}

#[test]
fn layout_rapid_changes_clamp_and_reset_persist() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let layout_path = dir.path().join("ui_layout.json");
    let mut app = blank_app();
    app.enable_persistence_paths(None, Some(layout_path.clone()));
    let writer = app.layout_writer.clone().unwrap();
    for width in 300..360 {
        let _ = app.update(Message::SplitterCommitted(
            SplitterKind::LeftWidth,
            width as f32,
        ));
    }
    assert!(writer.wait_idle(Duration::from_secs(2)));
    assert_eq!(UiLayout::load_from(&layout_path)?.left_width_px, 359.0);
    let _ = app.update(Message::SplitterCommitted(SplitterKind::LeftWidth, 9999.0));
    let _ = app.update(Message::SplitterCommitted(
        SplitterKind::InspectorWidth,
        9999.0,
    ));
    let _ = app.update(Message::SplitterCommitted(
        SplitterKind::TimelineHeight,
        9999.0,
    ));
    let mut layout = app.ui_layout().clone();
    layout.clamp_for_viewport(800.0, 600.0);
    assert!(layout.left_width_px + layout.inspector_width_px <= 800.0);
    assert!(layout.timeline_height_px <= 600.0);
    let _ = app.update(Message::WindowResized(iced::Size::new(700.0, 500.0)));
    assert!(app.ui_layout().left_width_px < 9999.0);
    let _ = app.update(Message::ResetLayout);
    assert_eq!(app.ui_layout().active_left_tab, LeftTab::Explorer);
    assert!(!app.ui_layout().left_collapsed);
    assert!(writer.wait_idle(Duration::from_secs(2)));
    assert_eq!(
        UiLayout::load_from(&layout_path)?.active_left_tab,
        LeftTab::Explorer
    );
    Ok(())
}

#[test]
fn theme_and_policy_changes_persist_through_settings_writer()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let settings_path = dir.path().join("settings.json");
    let mut app = blank_app();
    app.enable_persistence_paths(Some(settings_path.clone()), None);
    let _ = app.update(Message::SetTheme("tokyo-night".to_owned()));
    let _ = app.update(Message::SetMatchFirstClipPolicy(
        MatchFirstClipPolicy::Never,
    ));
    let settings_writer = app.settings_writer.clone().unwrap();
    assert!(settings_writer.wait_idle(Duration::from_secs(2)));
    let persisted = kerframe_session::settings_io::load_from(&settings_path)?;
    assert_eq!(persisted.theme, "tokyo-night");
    assert_eq!(
        persisted.general.match_first_clip,
        MatchFirstClipPolicy::Never
    );
    Ok(())
}

#[test]
fn substring_parsers_handle_srt_and_ass() -> Result<(), Box<dyn std::error::Error>> {
    let srt = "1\r\n00:00:01,000 --> 00:00:02,500\r\nHello\r\nworld\r\n\r\n2\r\n00:00:03,000 --> 00:00:04,000\r\nAgain\r\n";
    let cues = parse_srt(srt)?;
    assert_eq!(cues.len(), 2);
    assert_eq!(cues[0].start_us, 1_000_000);
    assert_eq!(cues[0].end_us, 2_500_000);
    assert_eq!(cues[0].text, "Hello\nworld");
    assert!(parse_srt("no cues").is_err());

    let ass = "[Script Info]\nTitle: Test\n[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\nDialogue: 0,0:00:01.00,0:00:02.50,Default,,0,0,0,,{\\i1}Hi, there\\Nline2\n";
    let cues = parse_ass(ass)?;
    assert_eq!(cues.len(), 1);
    assert_eq!(cues[0].start_us, 1_000_000);
    assert_eq!(cues[0].end_us, 2_500_000);
    assert_eq!(cues[0].text, "Hi, there\nline2");
    assert!(parse_ass("[Events]\nDialogue: broken").is_err());
    Ok(())
}

#[test]
fn import_subtitles_and_lut_assets_are_deduplicated() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let mut settings = Settings::default();
    settings.general.match_first_clip = MatchFirstClipPolicy::Ask;
    let mut app = app_with(
        Project::new(CanvasSettings::default()),
        settings,
        None,
        None,
    );
    let srt_path = dir.path().join("subs.srt");
    std::fs::write(
        &srt_path,
        "1\n00:00:00,000 --> 00:00:01,000\nHi\n\n2\n00:00:01,500 --> 00:00:02,000\nBye\n",
    )?;
    let prepared = prepare_import(&srt_path, None)?;
    let generation = app.project_generation;
    let _ = app.update(Message::ImportFinished {
        generation,
        path: srt_path,
        result: Ok(prepared),
    });
    assert!(
        app.action_error().is_none(),
        "import error: {:?}",
        app.action_error()
    );
    assert_eq!(app.snapshot().project().timeline.tracks.len(), 1);
    assert_eq!(
        app.snapshot().project().timeline.tracks[0].kind,
        TrackKind::OverlayText
    );
    assert_eq!(app.snapshot().project().timeline.tracks[0].clips.len(), 2);
    assert_eq!(app.engine.undo_depth(), 1);
    app.undo()?;
    assert!(app.snapshot().project().timeline.tracks.is_empty());
    let lut_path = dir.path().join("look.cube");
    std::fs::write(&lut_path, "TITLE \"Test\"\nLUT_3D_SIZE 2\n0 0 0\n")?;
    let prepared = prepare_import(&lut_path, None)?;
    let _ = app.update(Message::ImportFinished {
        generation,
        path: lut_path.clone(),
        result: Ok(prepared.clone()),
    });
    assert!(app.action_error().is_none(), "{:?}", app.action_error());
    assert_eq!(app.snapshot().project().assets.len(), 1);
    assert_eq!(
        app.snapshot()
            .project()
            .assets
            .values()
            .next()
            .map(|a| a.kind),
        Some(AssetKind::Lut)
    );
    let lut_revision = app.snapshot().revision();
    let _ = app.update(Message::ImportFinished {
        generation,
        path: lut_path,
        result: Ok(prepared),
    });
    assert!(app.action_error().is_none());
    assert_eq!(app.snapshot().revision(), lut_revision);
    assert_eq!(app.snapshot().project().assets.len(), 1);
    Ok(())
}

#[test]
fn import_image_match_ask_shows_banner_and_reimport_dedups()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let mut settings = Settings::default();
    settings.general.match_first_clip = MatchFirstClipPolicy::Ask;
    let mut app = app_with(
        Project::new(CanvasSettings::default()),
        settings,
        None,
        None,
    );
    let generation = app.project_generation;
    let png_path = dir.path().join("still.png");
    std::fs::write(&png_path, PNG_2X2)?;
    let prepared = prepare_import(&png_path, Some(dir.path()))?;
    let _ = app.update(Message::ImportFinished {
        generation,
        path: png_path.clone(),
        result: Ok(prepared.clone()),
    });
    assert!(app.action_error().is_none(), "{:?}", app.action_error());
    assert_eq!(app.snapshot().project().canvas.width, 1920);
    let banner = app.match_banner.clone().ok_or("match banner")?;
    assert_eq!((banner.width, banner.height), (2, 2));
    assert!(canvas_summary(&banner).contains("2×2"));
    let before_rev = app.snapshot().revision();
    let _ = app.update(Message::MatchFirstClip);
    assert!(app.match_banner.is_none());
    assert_eq!(app.snapshot().revision(), before_rev + 1);
    assert_eq!(app.snapshot().project().canvas.width, 2);
    assert_eq!(app.snapshot().project().canvas.height, 2);
    let before_assets = app.snapshot().project().assets.len();
    let _ = app.update(Message::ImportFinished {
        generation,
        path: png_path,
        result: Ok(prepared),
    });
    assert_eq!(app.snapshot().project().assets.len(), before_assets);
    Ok(())
}

#[test]
fn import_image_match_always_and_never_policies() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let png_path = dir.path().join("still.png");
    std::fs::write(&png_path, PNG_2X2)?;
    let prepared = prepare_import(&png_path, Some(dir.path()))?;
    let mut settings = Settings::default();
    settings.general.match_first_clip = MatchFirstClipPolicy::Always;
    let mut always_app = app_with(
        Project::new(CanvasSettings::default()),
        settings,
        None,
        None,
    );
    let generation = always_app.project_generation;
    let _ = always_app.update(Message::ImportFinished {
        generation,
        path: png_path.clone(),
        result: Ok(prepared.clone()),
    });
    assert!(always_app.action_error().is_none());
    assert_eq!(always_app.snapshot().project().canvas.width, 2);
    assert_eq!(always_app.snapshot().project().canvas.height, 2);
    assert_eq!(always_app.engine.undo_depth(), 1);
    let mut settings = Settings::default();
    settings.general.match_first_clip = MatchFirstClipPolicy::Never;
    let mut never_app = app_with(
        Project::new(CanvasSettings::default()),
        settings,
        None,
        None,
    );
    let generation = never_app.project_generation;
    let _ = never_app.update(Message::ImportFinished {
        generation,
        path: png_path,
        result: Ok(prepared),
    });
    assert!(never_app.match_banner.is_none());
    assert_eq!(never_app.snapshot().project().canvas.width, 1920);
    Ok(())
}

#[test]
fn import_video_creates_linked_audio_clips_without_mutating_video_tracks()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let metadata = AssetMetadata {
        duration_us: 2_000_000,
        width: 640,
        height: 360,
        fps: Some(Rational::new(60, 1)),
        video_codec: Some("h264".to_owned()),
        audio_streams: vec![
            AudioStreamInfo {
                stream_index: 1,
                codec: "aac".to_owned(),
                sample_rate: 48_000,
                channels: 2,
                language: None,
            },
            AudioStreamInfo {
                stream_index: 2,
                codec: "aac".to_owned(),
                sample_rate: 48_000,
                channels: 1,
                language: None,
            },
        ],
        ..AssetMetadata::default()
    };
    let prepared = PreparedImport::Media {
        path: dir.path().join("obs.mp4"),
        kind: AssetKind::Video,
        metadata,
        relative_path: String::new(),
        fallback_absolute_path: dir.path().join("obs.mp4").to_string_lossy().into_owned(),
    };
    let mut app = blank_app();
    let generation = app.project_generation;
    let _ = app.update(Message::ImportFinished {
        generation,
        path: dir.path().join("obs.mp4"),
        result: Ok(prepared),
    });
    assert!(app.action_error().is_none(), "{:?}", app.action_error());
    let snapshot = app.snapshot();
    let project = snapshot.project();
    let tracks = &project.timeline.tracks;
    assert_eq!(tracks.len(), 3);
    let video_track = tracks
        .iter()
        .find(|t| t.kind == TrackKind::Video)
        .ok_or("video track")?;
    assert_eq!(video_track.clips.len(), 1);
    let audio_tracks: Vec<_> = tracks
        .iter()
        .filter(|t| t.kind == TrackKind::Audio)
        .collect();
    assert_eq!(audio_tracks.len(), 2);
    assert_eq!(audio_tracks[0].clips.len(), 1);
    assert_eq!(audio_tracks[1].clips.len(), 1);
    assert_eq!(audio_tracks[0].clips[0].audio.stream_index, 1);
    assert_eq!(audio_tracks[1].clips[0].audio.stream_index, 2);
    let group = video_track.clips[0]
        .link_group
        .clone()
        .ok_or("link group")?;
    assert_eq!(audio_tracks[0].clips[0].link_group.as_ref(), Some(&group));
    assert_eq!(audio_tracks[1].clips[0].link_group.as_ref(), Some(&group));
    assert_eq!(app.engine.undo_depth(), 1);
    assert!(
        app.match_banner.is_some(),
        "first video clip asks to match canvas"
    );
    Ok(())
}

fn occupied_import_app(dir: &std::path::Path) -> Result<App, Box<dyn std::error::Error>> {
    let mut project = Project::new(CanvasSettings::default());
    project.insert_asset(Asset {
        id: AssetId::from("old-video"),
        kind: AssetKind::Video,
        relative_path: "old.mp4".to_owned(),
        fallback_absolute_path: dir.join("old.mp4").to_string_lossy().into_owned(),
        status: AssetStatus::Online,
        metadata: AssetMetadata {
            duration_us: 5_000_000,
            width: 640,
            height: 360,
            ..AssetMetadata::default()
        },
    });
    project.insert_asset(Asset {
        id: AssetId::from("old-audio"),
        kind: AssetKind::Audio,
        relative_path: "old.wav".to_owned(),
        fallback_absolute_path: dir.join("old.wav").to_string_lossy().into_owned(),
        status: AssetStatus::Online,
        metadata: AssetMetadata {
            duration_us: 5_000_000,
            audio_streams: vec![AudioStreamInfo {
                stream_index: 0,
                codec: "pcm".to_owned(),
                sample_rate: 48_000,
                channels: 2,
                language: None,
            }],
            ..AssetMetadata::default()
        },
    });
    let mut video = Track::new(TrackId::from("v1"), TrackKind::Video, "V1");
    video.push_clip(kerframe_core::Clip::new_media(
        kerframe_core::ClipId::from("old-video-clip"),
        AssetId::from("old-video"),
        0,
        0,
        1_000_000,
    ));
    let mut audio = Track::new(TrackId::from("a1"), TrackKind::Audio, "A1");
    audio.push_clip(kerframe_core::Clip::new_media(
        kerframe_core::ClipId::from("old-audio-clip"),
        AssetId::from("old-audio"),
        0,
        0,
        1_000_000,
    ));
    project.push_track(video);
    project.push_track(audio);
    Ok(app_with(project, Settings::default(), None, None))
}

#[test]
fn import_onto_occupied_v1_a1_creates_new_tracks_without_overwriting()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let mut app = occupied_import_app(dir.path())?;
    let prepared = PreparedImport::Media {
        path: dir.path().join("new.mp4"),
        kind: AssetKind::Video,
        metadata: AssetMetadata {
            duration_us: 2_000_000,
            width: 640,
            height: 360,
            fps: Some(Rational::new(30, 1)),
            video_codec: Some("h264".to_owned()),
            audio_streams: vec![AudioStreamInfo {
                stream_index: 1,
                codec: "aac".to_owned(),
                sample_rate: 48_000,
                channels: 2,
                language: None,
            }],
            ..AssetMetadata::default()
        },
        relative_path: String::new(),
        fallback_absolute_path: dir.path().join("new.mp4").to_string_lossy().into_owned(),
    };
    let generation = app.project_generation;
    let _ = app.update(Message::ImportFinished {
        generation,
        path: dir.path().join("new.mp4"),
        result: Ok(prepared),
    });
    assert!(app.action_error().is_none(), "{:?}", app.action_error());
    let snapshot = app.snapshot();
    let project = snapshot.project();
    assert_eq!(project.timeline.tracks.len(), 4);
    let clip_ids = |track: &Track| -> Vec<String> {
        track
            .clips
            .iter()
            .map(|clip| clip.id.as_str().to_owned())
            .collect()
    };
    assert_eq!(
        clip_ids(&project.timeline.tracks[0]),
        vec!["old-video-clip"]
    );
    assert_eq!(
        clip_ids(&project.timeline.tracks[1]),
        vec!["old-audio-clip"]
    );
    let new_tracks = &project.timeline.tracks[2..];
    let new_video = new_tracks
        .iter()
        .find(|track| track.kind == TrackKind::Video)
        .ok_or("new video track")?;
    let new_audio = new_tracks
        .iter()
        .find(|track| track.kind == TrackKind::Audio)
        .ok_or("new audio track")?;
    assert_eq!(new_video.clips.len(), 1);
    assert_eq!(new_audio.clips.len(), 1);
    assert_eq!(new_video.clips[0].timeline_start, 0);
    assert_eq!(new_video.clips[0].duration, 2_000_000);
    let group = new_video.clips[0].link_group.clone().ok_or("link group")?;
    assert_eq!(new_audio.clips[0].link_group.as_ref(), Some(&group));
    assert_eq!(app.engine.undo_depth(), 1);
    Ok(())
}

#[test]
fn bin_ui_messages_apply_transactions_and_undo_as_single_steps()
-> Result<(), Box<dyn std::error::Error>> {
    let mut project = project_with_asset(AssetKind::Lut, "asset", "look.cube");
    if let Some(asset) = project.assets.get_mut(&AssetId::from("asset")) {
        Arc::make_mut(asset).status = AssetStatus::Online;
    }
    let mut app = app_with(project, Settings::default(), None, None);
    let _ = app.update(Message::CreateBin);
    assert_eq!(app.snapshot().project().bins.len(), 1);
    let bin_id = app.snapshot().project().bins[0].id.clone();
    let _ = app.update(Message::CreateChildBin(bin_id));
    assert_eq!(app.snapshot().project().bins.len(), 2);
    let child_id = app.snapshot().project().bins[1].id.clone();
    let _ = app.update(Message::BeginRenameBin(child_id.clone()));
    let _ = app.update(Message::BinRenameInput("Interviews".to_owned()));
    let _ = app.update(Message::CommitBinRename);
    assert_eq!(app.snapshot().project().bins[1].name, "Interviews");
    let _ = app.update(Message::MoveAssetToBin(
        AssetId::from("asset"),
        Some(child_id.clone()),
    ));
    assert_eq!(
        app.snapshot().project().bins[1].asset_ids,
        vec![AssetId::from("asset")]
    );
    let _ = app.update(Message::RemoveBin(child_id));
    assert_eq!(app.snapshot().project().bins.len(), 1);
    app.undo()?;
    assert_eq!(app.snapshot().project().bins.len(), 2);
    assert_eq!(app.snapshot().project().bins[1].name, "Interviews");
    app.undo()?;
    assert!(app.snapshot().project().bins[1].asset_ids.is_empty());
    assert_eq!(app.engine.undo_depth(), 3);
    Ok(())
}

#[test]
fn batch_relink_missing_media_uses_directory_neighbors_and_one_transaction()
-> Result<(), Box<dyn std::error::Error>> {
    let old_dir = tempfile::tempdir()?;
    let new_dir = tempfile::tempdir()?;
    let a_path = new_dir.path().join("a.png");
    let b_path = new_dir.path().join("b.png");
    let unrelated = new_dir.path().join("other.png");
    std::fs::write(&a_path, PNG_2X2)?;
    std::fs::write(&b_path, PNG_2X2)?;
    std::fs::write(&unrelated, PNG_2X2)?;

    let mut project = Project::new(CanvasSettings::default());
    for (id, name) in [("a", "a.png"), ("b", "b.png"), ("c", "c.png")] {
        project.insert_asset(Asset::new(
            AssetId::from(id),
            AssetKind::Image,
            format!("media/{name}"),
            old_dir.path().join(name).to_string_lossy().into_owned(),
            AssetMetadata {
                width: 2,
                height: 2,
                ..AssetMetadata::default()
            },
        ));
    }
    let plan = plan_relink(&project, &a_path, Some(new_dir.path()))?;
    assert_eq!(plan.len(), 2, "only a.png and b.png exist: {plan:?}");
    assert!(
        plan.iter()
            .any(|target| target.asset_id == AssetId::from("a"))
    );
    assert!(
        plan.iter()
            .any(|target| target.asset_id == AssetId::from("b"))
    );
    let targets = plan;

    let mut app = app_with(
        project,
        Settings::default(),
        None,
        Some(new_dir.path().to_path_buf()),
    );
    let generation = app.project_generation;
    let _ = app.update(Message::RelinkFinished {
        generation,
        result: Ok(targets.clone()),
    });
    assert!(app.action_error().is_none(), "{:?}", app.action_error());
    let snapshot = app.snapshot();
    let project = snapshot.project();
    assert_eq!(
        project.assets[&AssetId::from("a")].status,
        AssetStatus::Online
    );
    assert_eq!(
        project.assets[&AssetId::from("b")].status,
        AssetStatus::Online
    );
    assert_eq!(
        project.assets[&AssetId::from("c")].status,
        AssetStatus::MissingMedia
    );
    assert_eq!(app.engine.undo_depth(), 1);
    app.undo()?;
    assert_eq!(
        app.snapshot().project().assets[&AssetId::from("a")].status,
        AssetStatus::MissingMedia
    );

    // Stale generation responses cannot mutate a newer project.
    let before = app.snapshot().project().clone();
    let _ = app.update(Message::RelinkFinished {
        generation: generation.saturating_sub(1),
        result: Ok(targets),
    });
    assert_eq!(app.snapshot().project(), &before);

    // A same-named file in a different old directory is not auto-relinked as a neighbour.
    let mut mixed = app.snapshot().project().clone();
    mixed.assets.insert(
        AssetId::from("d"),
        Arc::new(Asset::new(
            AssetId::from("d"),
            AssetKind::Image,
            "other/d.png".to_owned(),
            "/missing-old/other/d.png".to_owned(),
            AssetMetadata {
                width: 2,
                height: 2,
                ..AssetMetadata::default()
            },
        )),
    );
    let d_path = new_dir.path().join("d.png");
    std::fs::write(&d_path, PNG_2X2)?;
    let plan = plan_relink(&mixed, &a_path, Some(new_dir.path()))?;
    assert!(
        !plan
            .iter()
            .any(|target| target.asset_id == AssetId::from("d"))
    );

    // Missing neighbors produce a structured error without mutation.
    let empty_dir = tempfile::tempdir()?;
    let not_found = old_dir.path().join("c.png");
    let error = plan_relink(app.snapshot().project(), &not_found, Some(empty_dir.path()));
    // c.png is not in old_dir either, so the selected file check reports an error.
    assert!(error.is_err());
    Ok(())
}

#[test]
fn still_frame_ui_uses_full_canvas_and_never_mutates_project()
-> Result<(), Box<dyn std::error::Error>> {
    let _gpu_guard = gpu_test_guard();
    let Ok(gpu) = kerframe_render::GpuContext::new() else {
        return Ok(());
    };
    let dir = tempfile::tempdir()?;
    let mut project = Project::new(CanvasSettings {
        width: 64,
        height: 36,
        ..CanvasSettings::default()
    });
    project.metadata.name = "Still QA".to_owned();
    let mut app = app_with(project, Settings::default(), None, None);
    let _ = app.update(Message::SetPreviewScale(
        kerframe_session::PreviewScale::Half,
    ));
    let revision = app.snapshot().revision();
    let project = app.snapshot().project().clone();

    let png_path = dir.path().join("still.png");
    let mut provider = NoMedia;
    let result = kerframe_render::export_still_frame(
        gpu.device(),
        gpu.queue(),
        &kerframe_render::Compositor::new(gpu.device())?,
        &project,
        app.transport().playhead_us(),
        &mut provider,
        &png_path,
        None,
    )?;
    assert_eq!((result.width, result.height), (64, 36));
    assert!(png_path.is_file());
    let jpg_path = dir.path().join("still.jpg");
    let gpu_result = gpu.export_still_frame(&project, 0, &mut provider, &jpg_path, None);
    assert!(gpu_result.is_ok(), "shared GPU context still export");
    assert!(jpg_path.is_file());

    let _ = app.update(Message::StillExportFinished {
        path: png_path.clone(),
        result: Ok(result),
    });
    assert!(app.action_error().is_none());
    assert!(
        app.status_notice()
            .is_some_and(|notice| notice.contains("Still saved") && notice.contains("still.png"))
    );
    assert_eq!(
        app.notice.as_ref().and_then(|t| t.path()),
        Some(png_path.as_path())
    );

    assert_eq!(app.snapshot().revision(), revision);
    assert_eq!(app.snapshot().project(), &project);
    assert!(!app.is_project_dirty());

    let _ = app.update(Message::StillExportFinished {
        path: dir.path().join("bad.bmp"),
        result: Err("unsupported format".to_owned()),
    });
    assert!(app.action_error().is_some());
    Ok(())
}

struct NoMedia;
impl kerframe_session::media::FrameProvider for NoMedia {
    fn frames(
        &mut self,
        _request: &kerframe_session::media::FrameRequest<'_>,
    ) -> Result<kerframe_core::frames::FrameSet, kerframe_core::frames::FrameError> {
        Err(kerframe_core::frames::FrameError::Decode(
            "no media".to_owned(),
        ))
    }
}
