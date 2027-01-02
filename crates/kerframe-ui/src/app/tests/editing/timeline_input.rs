use super::*;
use crate::test_support::pause;
use iced::futures::StreamExt;
use iced::keyboard::Modifiers;
use kerframe_core::AssetId;

fn locked_alt_app() -> Result<App, Box<dyn std::error::Error>> {
    let mut project = Project::new(CanvasSettings {
        fps: Rational::new(30, 1),
        ..CanvasSettings::default()
    });
    let mut source = Track::new(TrackId::from("t1"), TrackKind::OverlayText, "T1");
    source.locked = true;
    source.push_clip(Clip::new_text(
        ClipId::from("a"),
        TextClipData::plain("a"),
        1_000_000,
        1_000_000,
    ));
    project.push_track(source);
    project.push_track(Track::new(
        TrackId::from("t2"),
        TrackKind::OverlayText,
        "T2",
    ));
    let mut app = test_app_with_project(project)?;
    app.set_timeline_tool(TimelineTool::Move);
    Ok(app)
}

#[test]
fn timeline_handles_coalesce_and_commit_once() -> Result<(), Box<dyn std::error::Error>> {
    use InteractiveEditKind::{DuplicateClips, TrimClip, VolumeDrag, WorkAreaDrag};
    for (kind, x, y, dx, dy) in [
        (TrimClip, 101., 106., 50., 0.),
        (DuplicateClips, 150., 106., 300., 0.),
        (WorkAreaDrag, 100., 10., 50., 0.),
        (VolumeDrag, 150., 163., 0., 18.),
    ] {
        let mut project = audio_move_project();
        project.timeline.work_area = Some((1_000_000, 3_000_000));
        let mut app = test_app_with_project(project)?;
        app.set_timeline_tool(TimelineTool::Move);
        let cache = canvas::Cache::new();
        let program = timeline_program(&app, &cache);
        let bounds = widget_bounds();
        let mut state = TimelineState::default();
        let p = Point::new(bounds.x + x, bounds.y + y);
        seed_timeline_geometry(&program, &mut state, bounds, p);
        if kind == DuplicateClips {
            let _ = timeline_mouse_update(
                &program,
                &mut state,
                &canvas::Event::Keyboard(iced::keyboard::Event::ModifiersChanged(Modifiers::ALT)),
                bounds,
                p,
            );
        }
        assert_eq!(
            timeline_press(&program, &mut state, bounds, p)
                .ok_or("press")?
                .0,
            None
        );
        assert_eq!(app.active_interactive_edit().map(|t| t.kind), Some(kind));
        let end = Point::new(p.x + dx, p.y + dy);
        for _ in 0..10 {
            let (m, status) =
                timeline_mouse_update(&program, &mut state, &move_drag_event(end), bounds, end)
                    .ok_or("motion")?;
            assert!(m.is_none());
            assert_eq!(status, iced::event::Status::Captured);
        }
        assert_eq!(
            timeline_redraw(&program, &mut state, bounds, end)
                .ok_or("redraw")?
                .0,
            None
        );
        assert_eq!(app.engine.undo_depth(), 0);
        if kind == TrimClip {
            assert!(app.preview_override().is_some_and(|p| p.trim.is_some()));
        }
        let message = timeline_mouse_update(
            &program,
            &mut state,
            &canvas::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
            bounds,
            end,
        )
        .ok_or("release")?
        .0
        .ok_or("commit")?;
        let _ = app.update(message);
        assert_eq!(
            app.engine.undo_depth(),
            1,
            "{kind:?} {:?}",
            app.action_error()
        );
        assert!(app.active_interactive_edit().is_none());
        app.undo()?;
    }
    Ok(())
}

#[test]
fn clipboard_and_export_range_are_session_state() -> Result<(), Box<dyn std::error::Error>> {
    use super::Action::*;
    let mut project = project_with_clips(
        Rational::new(30, 1),
        &[("a", 0, 1_000_000), ("b", 1_000_000, 1_000_000)],
    );
    project.timeline.work_area = Some((0, 1_000_000));
    for c in &mut Arc::make_mut(&mut project.timeline.tracks[0]).clips {
        Arc::make_mut(c).link_group = Some("pair".into());
    }
    let mut app = test_app_with_project(project)?;
    app.action(Export);
    assert_eq!(
        app.export_modal
            .as_ref()
            .and_then(|state| state.config.range),
        Some((0, 1_000_000))
    );
    app.action(Whole);
    assert_eq!(
        app.export_modal
            .as_ref()
            .and_then(|state| state.config.range),
        None
    );
    app.action(Close);
    app.action(Forward);
    app.action(Copy);
    assert_eq!(app.engine.undo_depth(), 0);
    app.action(Toggle);
    assert!(
        app.snapshot.project().timeline.tracks[0]
            .clips
            .iter()
            .all(|c| !c.enabled)
    );
    app.undo()?;
    app.action(Cut);
    assert_eq!(app.engine.undo_depth(), 1);
    assert!(app.snapshot.project().timeline.tracks[0].clips.is_empty());
    app.undo()?;
    app.action(Paste);
    let clips = &app.snapshot.project().timeline.tracks[0].clips;
    assert_eq!(clips.len(), 2);
    assert_ne!(clips[0].id, ClipId::from("a"));
    assert_eq!(clips[0].link_group, clips[1].link_group);
    assert_ne!(clips[0].link_group, Some("pair".into()));
    app.undo()?;
    app.set_track_locked("t1".into(), true);
    app.action(Forward);
    let revision = app.snapshot.revision();
    app.action(Cut);
    app.action(Paste);
    assert_eq!(app.snapshot.revision(), revision);
    assert_eq!(app.clipboard.clips.len(), 2);
    Ok(())
}

#[test]
fn context_menu_closes_on_escape_and_outside_click() -> Result<(), Box<dyn std::error::Error>> {
    let mut app = test_app_with_project(widget_project())?;
    let _ = app.update(Message::Menu(Point::new(20.0, 30.0), None, None, 0));
    assert!(app.menu.is_some());
    let _ = app.update(Message::Action(Action::Close));
    assert!(app.menu.is_none());
    let _ = app.update(Message::Menu(Point::new(20.0, 30.0), None, None, 0));
    assert!(app.menu.is_some());
    let _ = app.update(Message::Action(Action::Close));
    assert!(app.menu.is_none());
    let revision = app.snapshot().revision();
    app.set_asset_proxy_active(AssetId::from("asset"), true);
    assert!(app.proxy_assets.contains(&AssetId::from("asset")));
    assert_eq!(app.snapshot().revision(), revision);
    app.set_asset_proxy_active(AssetId::from("asset"), false);
    assert!(app.proxy_assets.is_empty());
    Ok(())
}

#[test]
fn shortcuts_use_physical_keys_accept_alt_x_and_reject_shift_combinations() {
    use iced::keyboard::key::{Code, Physical};
    use iced::keyboard::{Event as KeyEvent, Key, Location, Modifiers};
    let key_event = |code: Code, character: &str, modifiers: Modifiers| {
        iced::Event::Keyboard(KeyEvent::KeyPressed {
            key: Key::Character(character.to_owned().into()),
            modified_key: Key::Character(character.to_owned().into()),
            physical_key: Physical::Code(code),
            location: Location::Standard,
            modifiers,
            text: None,
            repeat: false,
        })
    };
    let shortcut = update::shortcut;
    assert_eq!(
        shortcut(key_event(Code::KeyC, "с", Modifiers::CTRL)),
        Some(Message::Action(Action::Copy))
    );
    assert_eq!(
        shortcut(key_event(Code::KeyX, "ч", Modifiers::CTRL)),
        Some(Message::Action(Action::Cut))
    );
    assert_eq!(
        shortcut(key_event(Code::KeyV, "м", Modifiers::CTRL)),
        Some(Message::Action(Action::Paste))
    );
    assert_eq!(
        shortcut(key_event(Code::KeyZ, "я", Modifiers::CTRL)),
        Some(Message::Undo)
    );
    assert_eq!(
        shortcut(key_event(
            Code::KeyZ,
            "Я",
            Modifiers::CTRL | Modifiers::SHIFT
        )),
        Some(Message::Redo)
    );
    assert_eq!(
        shortcut(key_event(Code::KeyV, "м", Modifiers::NONE)),
        Some(Message::SetTimelineTool(TimelineTool::Move))
    );
    assert_eq!(
        shortcut(key_event(Code::KeyC, "с", Modifiers::NONE)),
        Some(Message::SetTimelineTool(TimelineTool::Razor))
    );
    assert_eq!(
        shortcut(key_event(Code::Digit1, "1", Modifiers::SHIFT)),
        Some(Message::TogglePanel(PanelKind::Left))
    );
    assert_eq!(
        shortcut(key_event(Code::Digit2, "2", Modifiers::SHIFT)),
        Some(Message::TogglePanel(PanelKind::Inspector))
    );
    assert_eq!(
        shortcut(key_event(Code::Digit3, "3", Modifiers::SHIFT)),
        Some(Message::TogglePanel(PanelKind::Timeline))
    );
    assert_eq!(
        shortcut(key_event(Code::Digit2, "2", Modifiers::CTRL)),
        Some(Message::SetPreviewScale(PreviewScale::Half))
    );
    assert_eq!(
        shortcut(key_event(Code::Digit4, "4", Modifiers::CTRL)),
        Some(Message::SetPreviewScale(PreviewScale::Eighth))
    );
    assert_eq!(
        shortcut(key_event(Code::KeyD, "в", Modifiers::NONE)),
        Some(Message::Action(Action::Toggle))
    );
    assert_eq!(
        shortcut(key_event(Code::KeyA, "ф", Modifiers::NONE)),
        Some(Message::Action(Action::Forward))
    );
    assert_eq!(
        shortcut(key_event(Code::KeyI, "ш", Modifiers::NONE)),
        Some(Message::Action(Action::In))
    );
    assert_eq!(
        shortcut(key_event(Code::KeyO, "щ", Modifiers::NONE)),
        Some(Message::Action(Action::Out))
    );
    assert_eq!(
        shortcut(key_event(Code::KeyX, "≈", Modifiers::ALT)),
        Some(Message::Action(Action::Clear)),
        "Alt+X stays reachable on macOS Option+X layouts"
    );
    assert_eq!(shortcut(key_event(Code::KeyA, "A", Modifiers::SHIFT)), None);
    assert_eq!(
        shortcut(key_event(
            Code::KeyC,
            "C",
            Modifiers::CTRL | Modifiers::SHIFT
        )),
        None
    );
    assert_eq!(shortcut(key_event(Code::KeyD, "D", Modifiers::SHIFT)), None);
}

#[test]
fn rename_input_blocks_timeline_actions_until_closed() -> Result<(), Box<dyn std::error::Error>> {
    let project = project_with_clips(Rational::new(30, 1), &[("a", 0, 1_000_000)]);
    let mut app = test_app_with_project(project)?;
    app.action(Action::Forward);
    app.rename = Some((TrackId::from("t1"), "draft".to_owned()));
    let _ = app.update(Message::Action(Action::Delete));
    assert_eq!(app.snapshot().project().timeline.tracks[0].clips.len(), 1);
    assert_eq!(app.engine.undo_depth(), 0);
    let _ = app.update(Message::Action(Action::Close));
    assert!(app.rename.is_none());
    app.action(Action::Forward);
    let _ = app.update(Message::Action(Action::Delete));
    assert!(app.snapshot().project().timeline.tracks[0].clips.is_empty());
    assert_eq!(app.engine.undo_depth(), 1);
    Ok(())
}

#[test]
fn paste_and_add_track_ids_do_not_collide_after_reopen() -> Result<(), Box<dyn std::error::Error>> {
    use kerframe_core::{from_json_str, to_json_string};
    let mut project = project_with_clips(
        Rational::new(30, 1),
        &[("a", 0, 1_000_000), ("paste_0", 2_000_000, 1_000_000)],
    );
    Arc::make_mut(&mut project.timeline.tracks[0]).id = TrackId::from("track_video");
    let json = to_json_string(&project)?;
    let reopened = from_json_str(&json)?;
    let mut app = test_app_with_project(reopened)?;
    assert_eq!(app.snapshot().revision(), 0);
    app.selected_clips = BTreeSet::from([ClipId::from("a")]);
    app.action(Action::Copy);
    app.action(Action::Paste);
    assert!(
        app.action_error().is_none(),
        "paste after reopen must not hit duplicate IDs: {:?}",
        app.action_error()
    );
    let snapshot = app.snapshot();
    let clips = &snapshot.project().timeline.tracks[0].clips;
    assert!(clips.iter().any(|clip| clip.id.as_str() == "paste_0_2"));
    assert_eq!(app.engine.undo_depth(), 1);

    let _ = app.update(Message::AddTrack(TrackKind::Video));
    let _ = app.update(Message::AddTrack(TrackKind::Video));
    assert!(app.action_error().is_none());
    let ids: Vec<_> = app
        .snapshot()
        .project()
        .timeline
        .tracks
        .iter()
        .map(|track| track.id.clone())
        .collect();
    let unique: BTreeSet<_> = ids.iter().cloned().collect();
    assert_eq!(ids.len(), 3);
    assert_eq!(unique.len(), ids.len());
    assert!(!ids.contains(&TrackId::from("track_video_1")));
    assert!(ids.contains(&TrackId::from("track_video_2")));
    assert!(ids.contains(&TrackId::from("track_video_3")));
    Ok(())
}

#[test]
fn parameter_edits_do_not_stop_playback() -> Result<(), Box<dyn std::error::Error>> {
    let project = audio_move_project();
    let mut app = test_app_with_project(project)?;
    app.transport().update_end_us(10_000_000);
    let _ = app.update(Message::TogglePlayback);
    assert!(app.transport().is_playing());
    let before = app.transport().playhead_us();
    let _ = app.update(Message::Property(Box::new(PropertyChange::TrackGain {
        track_id: TrackId::from("audio"),
        gain_db: -9.0,
    })));
    assert!(app.action_error().is_none());
    assert!(app.transport().is_playing(), "gain edit must keep playing");
    let _ = app.update(Message::Action(Action::In));
    assert!(app.action_error().is_none());
    assert!(
        app.transport().is_playing(),
        "work area edit must keep playing"
    );
    pause(Duration::from_millis(8));
    assert!(app.transport().playhead_us() >= before);
    assert!(app.transport().is_playing());
    app.transport().pause();
    Ok(())
}

#[test]
fn scrub_tool_selects_clip_and_trims_with_clamped_live_preview()
-> Result<(), Box<dyn std::error::Error>> {
    let project = project_with_clips(Rational::new(30, 1), &[("a", 1_000_000, 2_000_000)]);
    let mut app = test_app_with_project(project)?;
    let cache = canvas::Cache::new();
    let bounds = widget_bounds();
    let viewport = app.timeline_view().viewport(bounds.width);
    let program = timeline_program(&app, &cache);
    let mut state = TimelineState::default();
    let clip_point = Point::new(bounds.x + viewport.time_to_x(2_000_000), bounds.y + 50.0);
    seed_timeline_geometry(&program, &mut state, bounds, clip_point);
    let (message, status) =
        timeline_press(&program, &mut state, bounds, clip_point).ok_or("clip press")?;
    assert!(message.is_none());
    let (message, _) = timeline_mouse_update(
        &program,
        &mut state,
        &canvas::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
        bounds,
        clip_point,
    )
    .ok_or("release")?;
    assert_eq!(message, Some(Message::Select(Some(ClipId::from("a")))));
    assert_eq!(status, iced::event::Status::Captured);
    if let Some(message) = message {
        let _ = app.update(message);
    }
    assert!(app.selected_clips.contains(&ClipId::from("a")));

    let mut state = TimelineState::default();
    let program = timeline_program(&app, &cache);
    let edge_point = Point::new(
        bounds.x + viewport.time_to_x(1_000_000) + 1.0,
        bounds.y + 50.0,
    );
    seed_timeline_geometry(&program, &mut state, bounds, edge_point);
    let (message, _) =
        timeline_press(&program, &mut state, bounds, edge_point).ok_or("trim press")?;
    assert_eq!(message, None);
    assert_eq!(
        app.active_interactive_edit().map(|edit| edit.kind),
        Some(InteractiveEditKind::TrimClip)
    );
    let outside = Point::new(bounds.x - 40.0, bounds.y + 50.0);
    let (message, status) = timeline_mouse_update(
        &program,
        &mut state,
        &move_drag_event(outside),
        bounds,
        outside,
    )
    .ok_or("trim motion")?;
    assert_eq!(message, None);
    assert_eq!(status, iced::event::Status::Captured);
    let (message, _) = timeline_mouse_update(
        &program,
        &mut state,
        &canvas::Event::Mouse(mouse::Event::CursorLeft),
        bounds,
        outside,
    )
    .ok_or("trim cursor left")?;
    assert_eq!(message, None);
    assert_eq!(
        app.active_interactive_edit().map(|edit| edit.kind),
        Some(InteractiveEditKind::TrimClip),
        "leaving the canvas must not cancel an active trim"
    );
    assert_eq!(
        timeline_redraw(&program, &mut state, bounds, outside)
            .ok_or("trim redraw")?
            .0,
        None
    );
    let clip = app.preview_override().ok_or("trim preview")?;
    assert_eq!(clip.trim, Some((kerframe_core::TrimEdge::Start, 0)));
    assert_eq!(clip.timeline_start, 0);
    let message = timeline_mouse_update(
        &program,
        &mut state,
        &canvas::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
        bounds,
        outside,
    )
    .ok_or("trim release")?
    .0
    .ok_or("trim commit")?;
    let _ = app.update(message);
    assert_eq!(app.engine.undo_depth(), 1);
    let snapshot = app.snapshot();
    let trimmed = &snapshot.project().timeline.tracks[0].clips[0];
    assert_eq!(
        (trimmed.timeline_start, trimmed.timeline_end()),
        (0, 3_000_000)
    );
    assert!(app.active_interactive_edit().is_none());
    app.undo()?;
    Ok(())
}

#[test]
fn alt_drag_duplicates_from_locked_source_track() -> Result<(), Box<dyn std::error::Error>> {
    let mut app = locked_alt_app()?;
    let cache = canvas::Cache::new();
    let bounds = widget_bounds();
    let program = timeline_program(&app, &cache);
    let mut state = TimelineState::default();
    let start = Point::new(bounds.x + 150.0, bounds.y + 106.0);
    seed_timeline_geometry(&program, &mut state, bounds, start);
    let _ = timeline_mouse_update(
        &program,
        &mut state,
        &canvas::Event::Keyboard(iced::keyboard::Event::ModifiersChanged(Modifiers::ALT)),
        bounds,
        start,
    );
    let (message, _) = timeline_press(&program, &mut state, bounds, start).ok_or("alt press")?;
    assert_eq!(message, None);
    assert_eq!(
        app.active_interactive_edit().map(|edit| edit.kind),
        Some(InteractiveEditKind::DuplicateClips)
    );
    let end = Point::new(bounds.x + 350.0, bounds.y + 50.0);
    let (message, status) =
        timeline_mouse_update(&program, &mut state, &move_drag_event(end), bounds, end)
            .ok_or("alt motion")?;
    assert_eq!(message, None);
    assert_eq!(status, iced::event::Status::Captured);
    let _ = timeline_redraw(&program, &mut state, bounds, end);
    let message = timeline_release(&program, &mut state, bounds, end)
        .ok_or("alt release")?
        .0
        .ok_or("alt commit")?;
    let _ = app.update(message);
    assert_eq!(app.engine.undo_depth(), 1, "{:?}", app.action_error());
    let snapshot = app.snapshot();
    let tracks = &snapshot.project().timeline.tracks;
    assert_eq!(tracks[0].clips.len(), 1);
    assert_eq!(tracks[1].clips.len(), 1);
    assert_eq!(tracks[1].clips[0].timeline_start, 3_000_000);
    assert_ne!(tracks[1].clips[0].id, ClipId::from("a"));
    assert!(app.active_interactive_edit().is_none());
    Ok(())
}

#[test]
fn alt_drag_outside_all_tracks_cancels_without_commit() -> Result<(), Box<dyn std::error::Error>> {
    let app = locked_alt_app()?;
    let cache = canvas::Cache::new();
    let bounds = widget_bounds();
    let program = timeline_program(&app, &cache);
    let mut state = TimelineState::default();
    let start = Point::new(bounds.x + 150.0, bounds.y + 106.0);
    seed_timeline_geometry(&program, &mut state, bounds, start);
    let _ = timeline_mouse_update(
        &program,
        &mut state,
        &canvas::Event::Keyboard(iced::keyboard::Event::ModifiersChanged(Modifiers::ALT)),
        bounds,
        start,
    );
    let (message, _) =
        timeline_press(&program, &mut state, bounds, start).ok_or("alt cancel press")?;
    assert_eq!(message, None);
    let outside = Point::new(bounds.x + 150.0, bounds.y + 250.0);
    let _ = timeline_mouse_update(
        &program,
        &mut state,
        &move_drag_event(outside),
        bounds,
        outside,
    );
    let _ = timeline_redraw(&program, &mut state, bounds, outside);
    let message = timeline_release(&program, &mut state, bounds, outside)
        .ok_or("alt cancel release")?
        .0;
    assert_eq!(message, None);
    assert!(
        app.active_interactive_edit().is_none(),
        "cancelled Alt+Drag must clear active_interactive_edit"
    );
    assert_eq!(app.engine.undo_depth(), 0, "cancelled drag must not commit");
    Ok(())
}

#[tokio::test]
async fn ruler_click_after_end_restores_status_and_notifies_stream()
-> Result<(), Box<dyn std::error::Error>> {
    let app = App::try_from_editor_options(
        EditorOptions {
            project: video_project_with_work_area(),
            project_dir: None,
            project_path: None,
            playback: None,
            playback_error: None,
        },
        Settings::default(),
        ThemeRegistry::builtin(),
    )?;
    let transport = Arc::clone(&app.transport);
    assert!(transport.apply_playback_event(kerframe_session::audio::PlaybackEvent::EndOfInput));
    assert_eq!(
        app.status_line().map(|(status, _)| status),
        Some("End of input".to_owned())
    );
    let key = TransportSubscriptionKey(Arc::clone(&transport));
    let mut stream = transport_event_stream(&key);
    let cache = canvas::Cache::new();
    let program = timeline_program(&app, &cache);
    let bounds = widget_bounds();
    let mut state = TimelineState::default();
    let point = Point::new(bounds.x + 50.0, bounds.y + 10.0);
    let (message, _) = timeline_press(&program, &mut state, bounds, point).ok_or("ruler press")?;
    assert_eq!(message, None, "ruler scrub press stays zero-message");
    assert_eq!(
        app.status_line().map(|(status, _)| status),
        Some("Audio: no playback device".to_owned()),
        "zero-message ruler scrub must restore the displayed status immediately"
    );
    let item = tokio::time::timeout(Duration::from_secs(2), stream.next())
        .await
        .map_err(|_| "status stream timed out")?
        .ok_or("status stream ended")?;
    assert!(
        matches!(item, TransportStreamEvent::Status),
        "status change must wake the UI subscription without a button press"
    );
    let (message, _) = timeline_mouse_update(
        &program,
        &mut state,
        &canvas::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
        bounds,
        point,
    )
    .ok_or("ruler release")?;
    assert_eq!(message, None, "ruler scrub release stays zero-message");
    Ok(())
}

#[test]
fn handle_release_without_cursor_uses_local_point_at_nonzero_origin()
-> Result<(), Box<dyn std::error::Error>> {
    use InteractiveEditKind::{TrimClip, VolumeDrag, WorkAreaDrag};
    let run = |kind: InteractiveEditKind,
               x: f32,
               y: f32,
               dx: f32,
               dy: f32,
               cursor_unavailable: bool|
     -> Result<Project, Box<dyn std::error::Error>> {
        let mut project = audio_move_project();
        project.timeline.work_area = Some((1_000_000, 3_000_000));
        let mut app = test_app_with_project(project)?;
        app.set_timeline_tool(TimelineTool::Move);
        let cache = canvas::Cache::new();
        let program = timeline_program(&app, &cache);
        let bounds = widget_bounds();
        assert!((bounds.x - 40.0).abs() < f32::EPSILON);
        let mut state = TimelineState::default();
        let p = Point::new(bounds.x + x, bounds.y + y);
        seed_timeline_geometry(&program, &mut state, bounds, p);
        assert_eq!(
            timeline_press(&program, &mut state, bounds, p)
                .ok_or("press")?
                .0,
            None
        );
        assert_eq!(app.active_interactive_edit().map(|e| e.kind), Some(kind));
        let end = Point::new(p.x + dx, p.y + dy);
        let (message, status) =
            timeline_mouse_update(&program, &mut state, &move_drag_event(end), bounds, end)
                .ok_or("motion")?;
        assert_eq!(message, None);
        assert_eq!(status, iced::event::Status::Captured);
        assert_eq!(
            timeline_redraw(&program, &mut state, bounds, end)
                .ok_or("redraw")?
                .0,
            None
        );
        let message = if cursor_unavailable {
            let action = <TimelineProgram<'_> as canvas::Program<Message>>::update(
                &program,
                &mut state,
                &canvas::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
                bounds,
                mouse::Cursor::Unavailable,
            )
            .ok_or("release")?;
            let (message, _, _) = action.into_inner();
            message.ok_or("commit")?
        } else {
            timeline_mouse_update(
                &program,
                &mut state,
                &canvas::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
                bounds,
                end,
            )
            .ok_or("release")?
            .0
            .ok_or("commit")?
        };
        let _ = app.update(message);
        assert_eq!(
            app.engine.undo_depth(),
            1,
            "{kind:?} {:?}",
            app.action_error()
        );
        Ok(app.snapshot().project().clone())
    };
    for (kind, x, y, dx, dy) in [
        (TrimClip, 101.0, 106.0, 50.0, 0.0),
        (WorkAreaDrag, 100.0, 10.0, 50.0, 0.0),
        (VolumeDrag, 150.0, 163.0, 0.0, 18.0),
    ] {
        let with_cursor = run(kind, x, y, dx, dy, false)?;
        let without_cursor = run(kind, x, y, dx, dy, true)?;
        assert_eq!(
            with_cursor, without_cursor,
            "{kind:?} release without cursor must commit the same edit at nonzero origin"
        );
    }
    Ok(())
}

#[test]
fn scrub_tool_alt_drag_duplicates_clip_like_move() -> Result<(), Box<dyn std::error::Error>> {
    let mut project = Project::new(CanvasSettings {
        fps: Rational::new(30, 1),
        ..CanvasSettings::default()
    });
    let mut source = Track::new(TrackId::from("t1"), TrackKind::OverlayText, "T1");
    source.push_clip(Clip::new_text(
        ClipId::from("a"),
        TextClipData::plain("a"),
        1_000_000,
        1_000_000,
    ));
    project.push_track(source);
    project.push_track(Track::new(
        TrackId::from("t2"),
        TrackKind::OverlayText,
        "T2",
    ));
    let mut app = test_app_with_project(project)?;
    assert_eq!(app.timeline_tool(), TimelineTool::Move);
    let cache = canvas::Cache::new();
    let bounds = widget_bounds();
    let program = timeline_program(&app, &cache);
    let mut state = TimelineState::default();
    let start = Point::new(bounds.x + 150.0, bounds.y + 106.0);
    seed_timeline_geometry(&program, &mut state, bounds, start);
    let _ = timeline_mouse_update(
        &program,
        &mut state,
        &canvas::Event::Keyboard(iced::keyboard::Event::ModifiersChanged(Modifiers::ALT)),
        bounds,
        start,
    );
    assert_eq!(
        timeline_press(&program, &mut state, bounds, start)
            .ok_or("press")?
            .0,
        None
    );
    assert_eq!(
        app.active_interactive_edit().map(|edit| edit.kind),
        Some(InteractiveEditKind::DuplicateClips)
    );
    let end = Point::new(bounds.x + 350.0, bounds.y + 50.0);
    let (message, status) =
        timeline_mouse_update(&program, &mut state, &move_drag_event(end), bounds, end)
            .ok_or("motion")?;
    assert_eq!(message, None);
    assert_eq!(status, iced::event::Status::Captured);
    assert_eq!(
        timeline_redraw(&program, &mut state, bounds, end)
            .ok_or("redraw")?
            .0,
        None
    );
    let message = timeline_mouse_update(
        &program,
        &mut state,
        &canvas::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
        bounds,
        end,
    )
    .ok_or("release")?
    .0
    .ok_or("commit")?;
    let _ = app.update(message);
    assert_eq!(app.engine.undo_depth(), 1, "{:?}", app.action_error());
    let snapshot = app.snapshot();
    let tracks = &snapshot.project().timeline.tracks;
    assert_eq!(tracks[0].clips.len(), 1);
    assert_eq!(tracks[1].clips.len(), 1);
    assert_ne!(tracks[1].clips[0].id, ClipId::from("a"));
    assert!(app.active_interactive_edit().is_none());
    Ok(())
}
