use super::subscription::subscription;
use crate::app::{
    Action, App, Message, SafeZoneMode,
    tests::{move_test_project, test_app_with_project},
};
use crate::modals::settings::SettingsMessage;
use crate::modals::settings::{SettingsField, SettingsMessage as Settings};
use InteractiveEditKind::{
    DuplicateClips, FadeDrag, InspectorDrag, MarkerDrag, MoveClip, TrackGainDrag, TrimClip,
    VolumeDrag, WorkAreaDrag,
};
use kerframe_session::control::{Bridge, McpBridgeStatus};
use kerframe_session::control::{UiControlError, UiEvent, UiMcpRequest as Request};
use kerframe_session::playback::preview_control::InteractiveEditKind;

use iced::{
    advanced::subscription::into_recipes,
    futures::{StreamExt, stream},
};
use kerframe_core::{
    ApplyOutcome, ClipId, EditCommand, EditSource, Track, TrackId, TrackKind, Transaction,
};
use kerframe_core::{AssetKind, AssetMetadata, CoreError, ProjectEvent};
use kerframe_render::PreviewOverride;
use kerframe_session::importing::{PreparedImport, SubtitleCue, prepare_import};
use std::sync::Arc;
use tokio::sync::oneshot;
use tokio::sync::{mpsc, watch};

fn request<T>(
    app: &mut App,
    make: impl FnOnce(oneshot::Sender<T>) -> Request,
) -> Result<T, oneshot::error::TryRecvError> {
    let (reply, mut rx) = oneshot::channel();
    app.mcp_event(UiEvent::Request(make(reply)));
    rx.try_recv()
}

fn edit(
    expected: u64,
) -> impl FnOnce(oneshot::Sender<Result<ApplyOutcome, UiControlError>>) -> Request {
    move |reply| Request::ApplyTransaction {
        tx: Transaction::new(
            "agent track",
            EditSource::Human,
            vec![EditCommand::AddTrack {
                track: Track::new(TrackId::from("mcp"), TrackKind::Video, "MCP"),
            }],
        ),
        expected_revision: Some(expected),
        reply,
    }
}

#[test]
fn mcp_edits_share_history_and_respect_transient_gestures() -> Result<(), Box<dyn std::error::Error>>
{
    let mut app = test_app_with_project(move_test_project())?;
    let initial = app.snapshot();
    let revision = initial.revision();

    assert!(
        matches!(request(&mut app, edit(revision + 1))?, Err(UiControlError::RevisionMismatch { expected, actual }) if expected == revision + 1 && actual == revision)
    );

    let placement = PreviewOverride {
        video_fade: None,
        group: Vec::new(),
        trim: None,
        clip_id: ClipId::from("a"),
        source_start: 1_000_000,
        target_track_id: TrackId::from("t2"),
        timeline_start: 3_000_000,
        position: None,
        scale: None,
        rotation: None,
        crop: None,
        fit: None,
    };

    let drag = app.preview_controller.begin_interactive_edit(
        InteractiveEditKind::Gizmo,
        initial.identity(),
        revision,
    );

    app.preview_controller.move_preview(drag, Some(placement));
    assert!(app.preview_override().is_some());
    assert_read_only(&mut app)?;

    let _ = app.update(Message::Action(Action::Close));
    assert!(app.active_interactive_edit().is_none());
    let _ = app.update(Message::ToggleBypassAllFx);
    let _ = app.update(Message::ToggleZoom);
    let _ = app.update(Message::ToggleLoop);
    app.set_safe_zone_mode(SafeZoneMode::Broadcast16x9);

    assert!(app.bypass_all_fx());
    let applied = request(&mut app, edit(revision))??;
    assert!(matches!(
        applied.event,
        ProjectEvent::TransactionApplied {
            source: EditSource::Agent,
            ..
        }
    ));

    assert_eq!(applied.revision, revision + 1);
    assert!(app.is_project_dirty());
    assert!(
        app.snapshot()
            .project()
            .find_track(&TrackId::from("mcp"))
            .is_some()
    );

    let undone = request(&mut app, |reply| Request::Undo { reply })??;
    assert_eq!(undone.revision, revision + 2);
    assert_eq!(app.snapshot().project(), initial.project());
    retry_imports(&mut app)?;

    Ok(())
}

#[tokio::test]
async fn mcp_subscription_delivers_once_and_updates_open_settings()
-> Result<(), Box<dyn std::error::Error>> {
    let mut app = test_app_with_project(move_test_project())?;
    let (settings, mut config) = watch::channel(None);
    let (events, rx) = mpsc::channel(4);
    let (control, requests) = mpsc::channel(2);
    let bridge = Bridge::new(settings, requests, rx);
    let mut messages = into_recipes(subscription(&bridge).map(Message::Mcp))
        .pop()
        .ok_or("missing subscription")?
        .stream(Box::pin(stream::pending()));
    app.attach_mcp(Some(bridge));

    assert_eq!(
        config.borrow_and_update().as_ref().map(|c| &c.settings),
        Some(&app.settings.mcp)
    );

    let _ = app.update(Message::OpenMcp);
    let path = r"\\.\pipe\kerframe-mcp-123";
    events
        .send(UiEvent::Status {
            generation: 1,
            status: McpBridgeStatus::Socket(path.into()),
        })
        .await?;

    let _ = app.update(messages.next().await.ok_or("missing status")?);
    let status = &app.settings_modal_state().ok_or("modal")?.mcp.status;
    assert!(status.token().is_none());

    let pretty = status.snippet().ok_or("config")?;
    assert!(pretty.contains("\n  \"mcpServers\""));
    let snippet: serde_json::Value = serde_json::from_str(&pretty)?;

    assert_eq!(
        snippet["mcpServers"]["kerframe"]["command"],
        std::env::current_exe()?.to_string_lossy().as_ref()
    );
    assert_eq!(snippet["mcpServers"]["kerframe"]["args"][1], path);

    let (reply, rx) = oneshot::channel();
    control.send(Request::GetSnapshot { reply }).await?;
    let _ = app.update(messages.next().await.ok_or("missing snapshot")?);

    assert!(Arc::ptr_eq(&rx.await?.0, &app.snapshot));
    events.send(UiEvent::Log("command".into())).await?;
    let log = messages.next().await.ok_or("missing log")?;
    let _ = app.update(log.clone());
    let _ = app.update(log);

    assert_eq!(app.mcp.recent.len(), 1);
    let _ = app.update(Message::Settings(SettingsMessage::ToggleMcpEnabled(false)));

    assert!(config.has_changed()?);
    assert!(!config.borrow().as_ref().ok_or("settings")?.settings.enabled);
    app.mcp_event(UiEvent::Status {
        generation: 1,
        status: McpBridgeStatus::Socket(path.into()),
    });

    assert!(matches!(app.mcp.status, McpBridgeStatus::Disabled));
    Ok(())
}

fn assert_read_only(app: &mut App) -> Result<(), Box<dyn std::error::Error>> {
    let initial = app.snapshot();
    let revision = initial.revision();
    let apply = request(app, edit(revision))?;
    let undo = request(app, |reply| Request::Undo { reply })?;

    let preflight = request(app, |reply| Request::BeginImport { reply })?;

    assert!(
        matches!(preflight,Err(UiControlError::BusyInteractiveEdit { revision: busy }) if busy == revision)
    );
    for prepared in imports() {
        let import = request(app, |reply| Request::Import {
            base: Arc::clone(&initial),
            prepared: Box::new(prepared),
            track_id: None,
            reply,
        })?;

        assert!(
            matches!(import,Err(UiControlError::BusyInteractiveEdit { revision: busy }) if busy == revision)
        );
    }

    for result in [apply, undo] {
        assert!(
            matches!(result,Err(UiControlError::BusyInteractiveEdit{revision:busy}) if busy==revision)
        );
    }

    let (snapshot, _) = request(app, |reply| Request::GetSnapshot { reply })?;
    assert!(Arc::ptr_eq(&initial, &snapshot));
    Ok(())
}

#[test]
fn pending_recovery_preserves_snapshot_and_rejects_mutations()
-> Result<(), Box<dyn std::error::Error>> {
    let mut app = test_app_with_project(move_test_project())?;
    app.recovery_prompt = Some(crate::app::RecoveryPromptState {
        candidates: Vec::new(),
        requested_path: None,
    });

    assert_read_only(&mut app)?;
    app.recovery_prompt = None;
    retry_imports(&mut app)?;
    let revision = app.snapshot().revision();
    request(&mut app, edit(revision))??;

    Ok(())
}

#[test]
fn drag_guards_cover_timeline_audio_and_inspector_tokens() -> Result<(), Box<dyn std::error::Error>>
{
    let mut app = test_app_with_project(move_test_project())?;

    for kind in [
        MoveClip,
        TrimClip,
        DuplicateClips,
        VolumeDrag,
        WorkAreaDrag,
        TrackGainDrag,
        FadeDrag,
        MarkerDrag,
        InspectorDrag,
    ] {
        let snapshot = app.snapshot();
        let token = app.preview_controller.begin_interactive_edit(
            kind,
            snapshot.identity(),
            snapshot.revision(),
        );

        assert_read_only(&mut app)?;
        app.preview_controller.finish_move_edit(token, false);
        request(&mut app, edit(snapshot.revision()))??;
        request(&mut app, |reply| Request::Undo { reply })??;
    }

    Ok(())
}

#[test]
fn port_changes_only_on_current_draft_commit() -> Result<(), Box<dyn std::error::Error>> {
    let mut app = test_app_with_project(move_test_project())?;
    let (settings, mut config) = watch::channel(None);
    app.attach_mcp(Some(Bridge::new(
        settings,
        mpsc::channel(1).1,
        mpsc::channel(1).1,
    )));

    let _ = app.update(Message::OpenMcp);
    let _ = app.update(Message::Settings(Settings::SetMcpTransport(
        kerframe_core::settings::McpTransport::LoopbackTcp,
    )));
    let initial = config.borrow_and_update().clone().ok_or("config")?;
    let field = SettingsField::McpLoopbackPort;

    for digits in ["9", "94", "943", "9433"] {
        let _ = app.update(Message::Settings(Settings::TextChanged(
            field,
            digits.into(),
        )));
    }

    for stale in ["9", "94", "943"] {
        let _ = app.update(Message::Settings(Settings::CommitMcpPort(stale.into())));
    }

    assert!(!config.has_changed()?);
    assert_eq!(app.settings.mcp, initial.settings);
    let _ = app.update(Message::Settings(Settings::CommitMcpPort("9433".into())));
    let current = config.borrow_and_update().clone().ok_or("config")?;

    assert_eq!(current.generation, initial.generation + 1);
    assert_eq!(current.settings.loopback_port, 9433);
    let _ = app.update(Message::Settings(Settings::TextChanged(
        field,
        "65536".into(),
    )));
    let _ = app.update(Message::Settings(Settings::Close));

    assert!(!config.has_changed()?);
    let _ = app.update(Message::OpenMcp);
    let _ = app.update(Message::Settings(Settings::TextChanged(
        field,
        "9434".into(),
    )));
    let _ = app.update(Message::Settings(Settings::Close));

    assert_eq!(app.settings.mcp.loopback_port, 9434);
    Ok(())
}

fn imports() -> [PreparedImport; 2] {
    [
        PreparedImport::Media {
            path: "still.png".into(),
            kind: AssetKind::Image,
            metadata: AssetMetadata {
                width: 128,
                height: 128,
                ..Default::default()
            },
            relative_path: "still.png".into(),
            fallback_absolute_path: "/still.png".into(),
        },
        PreparedImport::Subtitles {
            path: "title.srt".into(),
            cues: vec![SubtitleCue {
                start_us: 0,
                end_us: 500_000,
                text: "Title".into(),
            }],
        },
    ]
}

fn retry_imports(app: &mut App) -> Result<(), Box<dyn std::error::Error>> {
    let exports = kerframe_session::ExportService::new();
    let bridge = exports.bridge();
    app.attach_export_bridge_for_test(bridge.clone());

    for prepared in imports() {
        let (base, _) = request(app, |reply| Request::BeginImport { reply })??;
        let result = request(app, |reply| Request::Import {
            base: Arc::clone(&base),
            prepared: Box::new(prepared),
            track_id: None,
            reply,
        })??;

        assert!(matches!(
            result.event,
            ProjectEvent::TransactionApplied {
                source: EditSource::Agent,
                ..
            }
        ));
        assert_eq!(result.revision, base.revision() + 1);
        assert!(Arc::ptr_eq(
            &bridge.current_snapshot()?.project,
            &result.snapshot
        ));
        assert!(
            result.snapshot.assets.len() == base.assets.len() + 1
                || result.snapshot.timeline.tracks.len() == base.timeline.tracks.len() + 1
        );

        request(app, |reply| Request::Undo { reply })??;
        assert_eq!(app.snapshot().project(), base.project());
        assert!(Arc::ptr_eq(
            &bridge.current_snapshot()?.project,
            &app.snapshot()
        ));
    }

    Ok(())
}

#[tokio::test]
async fn competing_revisions_and_atomic_failure_share_the_editor_queue()
-> Result<(), Box<dyn std::error::Error>> {
    let mut app = test_app_with_project(move_test_project())?;
    let initial = app.snapshot();
    let revision = initial.revision();
    let (a, first) = oneshot::channel();
    let (b, second) = oneshot::channel();
    let (control, mut requests) = mpsc::channel(2);

    let (one, two) = tokio::join!(
        control.send(edit(revision)(a)),
        control.send(edit(revision)(b))
    );
    one?;
    two?;
    for _ in 0..2 {
        app.mcp_event(UiEvent::Request(requests.try_recv()?));
    }

    let results = [first.await?, second.await?];
    assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
    assert!(results.iter().any(|r| matches!(r, Err(UiControlError::RevisionMismatch { expected, actual }) if *expected == revision && *actual == revision + 1)));

    let committed = app.snapshot();
    let failed = request(&mut app, |reply| Request::ApplyTransaction {
        tx: Transaction::new(
            "batch",
            EditSource::Agent,
            vec![
                EditCommand::SetWorkArea {
                    range: Some((0, 1000)),
                },
                EditCommand::RemoveTrack {
                    track_id: "missing".into(),
                },
            ],
        ),
        expected_revision: Some(committed.revision()),
        reply,
    })?;

    assert!(matches!(failed, Err(UiControlError::Core(_))));
    assert!(Arc::ptr_eq(&committed, &app.snapshot()));
    request(&mut app, |reply| Request::Undo { reply })??;
    assert_eq!(app.snapshot().project(), initial.project());
    assert!(matches!(
        request(&mut app, |reply| Request::Undo { reply })?,
        Err(UiControlError::Core(CoreError::NothingToUndo))
    ));
    Ok(())
}

#[test]
fn json_cues_use_requested_overlay_and_reject_incompatible_tracks()
-> Result<(), Box<dyn std::error::Error>> {
    let mut app = test_app_with_project(move_test_project())?;
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("captions.json");
    std::fs::write(&path, r#"[{"start_us":100,"end_us":900,"text":"First"}]"#)?;
    let prepared = prepare_import(&path, None)?;
    let initial = app.snapshot();

    let imported = request(&mut app, |reply| Request::Import {
        base: Arc::clone(&initial),
        prepared: Box::new(prepared.clone()),
        track_id: Some("t2".into()),
        reply,
    })??;

    assert_eq!(
        imported.snapshot.timeline.tracks.len(),
        initial.timeline.tracks.len()
    );
    assert_eq!(
        imported
            .snapshot
            .find_track(&"t2".into())
            .ok_or("missing t2")?
            .1
            .clips
            .len(),
        1
    );

    assert_eq!(app.agent_clips.len(), 1);
    request(&mut app, edit(imported.revision))??;
    assert!(app.agent_clips.is_empty());
    let base = app.snapshot();
    let rejected = request(&mut app, |reply| Request::Import {
        base: Arc::clone(&base),
        prepared: Box::new(prepared),
        track_id: Some("mcp".into()),
        reply,
    })?;

    assert!(matches!(rejected, Err(UiControlError::Core(_))));
    assert!(Arc::ptr_eq(&app.snapshot(), &base));
    Ok(())
}

#[test]
fn agent_outline_follows_committed_clips_and_ignores_stale_input()
-> Result<(), Box<dyn std::error::Error>> {
    let mut app = test_app_with_project(move_test_project())?;
    let move_to = |time| {
        Transaction::new(
            "move",
            EditSource::Human,
            vec![EditCommand::MoveClip {
                clip_id: "a".into(),
                target_track_id: "t1".into(),
                timeline_start: time,
            }],
        )
    };

    let first = request(&mut app, |reply| Request::ApplyTransaction {
        tx: move_to(0),
        expected_revision: None,
        reply,
    })??;
    let rejected = request(&mut app, edit(first.revision + 1))?;
    let _ = app.update(Message::Frame);
    let _ = app.update(Message::TransportStatus);

    assert!(matches!(
        rejected,
        Err(UiControlError::RevisionMismatch { .. })
    ));
    assert_eq!(app.agent_clips.len(), 1);
    assert!(app.agent_clips.contains(&ClipId::from("a")));
    assert!(app.selected_clips.is_empty());

    let second = request(&mut app, |reply| Request::ApplyTransaction {
        tx: move_to(500_000),
        expected_revision: Some(first.revision),
        reply,
    })??;
    let _ = app.update(Message::DismissAgentHighlight(first.revision));

    assert!(app.agent_clips.contains(&ClipId::from("a")));

    let _ = app.update(Message::DismissAgentHighlight(second.revision));

    assert!(app.agent_clips.is_empty());
    assert!(Arc::ptr_eq(&app.snapshot(), &second.snapshot));

    app.undo()?;
    assert_eq!(
        app.snapshot()
            .find_clip(&"a".into())
            .ok_or("clip a")?
            .2
            .timeline_start,
        0
    );
    app.redo()?;
    assert!(app.agent_clips.is_empty());

    request(&mut app, |reply| Request::ApplyTransaction {
        tx: move_to(0),
        expected_revision: None,
        reply,
    })??;
    app.apply_transaction(move_to(1_000_000))?;
    assert!(app.agent_clips.is_empty());

    request(&mut app, |reply| Request::ApplyTransaction {
        tx: move_to(0),
        expected_revision: None,
        reply,
    })??;
    app.load_project(move_test_project())?;

    assert!(app.agent_clips.is_empty());
    Ok(())
}
