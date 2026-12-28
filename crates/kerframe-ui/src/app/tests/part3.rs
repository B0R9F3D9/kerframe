//! Test group.

use super::*;

#[tokio::test]
async fn paused_timeline_media_results_wake_app_and_render_gpu_frame_without_tick()
-> Result<(), Box<dyn std::error::Error>> {
    use super::{TimelineMediaSubscriptionKey, timeline_media_event_stream};
    use iced::futures::StreamExt as _;
    use kerframe_core::{AssetId, AssetStatus};
    use kerframe_media::{asset_from_probe, probe_file};

    let dir = tempfile::tempdir()?;
    let wav = dir.path().join("tone.wav");
    write_test_wav(&wav)?;
    let probe = probe_file(&wav)?;
    let mut asset = asset_from_probe(AssetId::from("tone"), &wav, dir.path(), &probe);
    asset.status = AssetStatus::Online;
    let mut project = Project::new(CanvasSettings::default());
    project
        .assets
        .insert(asset.id.clone(), Arc::new(asset.clone()));
    let mut track = Track::new(TrackId::from("audio"), TrackKind::Audio, "Audio");
    track.push_clip(Clip::new_media(
        ClipId::from("tone-clip"),
        asset.id.clone(),
        0,
        0,
        500_000,
    ));
    project.push_track(track);
    let mut app = App::try_from_editor_options(
        EditorOptions {
            project,
            project_dir: Some(dir.path().to_path_buf()),
            project_path: None,
            playback: None,
            playback_error: Some("test audio disabled".to_owned()),
        },
        Settings::default(),
        ThemeRegistry::builtin(),
    )?;
    app.timeline_media = Arc::new(TimelineMediaService::with_cache_root(
        dir.path().join("cache"),
        app.project_generation,
    ));
    assert!(!app.transport().is_playing());
    let key = TimelineMediaSubscriptionKey(Arc::clone(&app.timeline_media));
    let mut stream = timeline_media_event_stream(&key);
    let _ = app.update(Message::TimelineBounds {
        width: 800.0,
        height: 300.0,
    });
    assert!(app.timeline_media.pending_counts().0 > 0);
    let ready = tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let Some(()) = stream.next().await else {
                break false;
            };
            let _ = app.update(Message::TimelineMediaReady);
            let frame = app.timeline_media.build_gpu_frame(
                &app.snapshot,
                &app.tokens,
                &app.timeline_view.viewport(800.0),
                800.0,
                300.0,
            );
            if frame.peaks.as_ref().is_some_and(|peaks| peaks.count() > 0) {
                break true;
            }
        }
    })
    .await
    .unwrap_or(false);
    assert!(
        ready,
        "paused app must process media readiness and draw waveforms"
    );
    assert!(!app.transport().is_playing());

    // Loading a project with the same AssetId/clip IDs must reset media session and stale
    // results; the new project is scheduled afresh.
    let replacement = {
        let mut project = Project::new(CanvasSettings::default());
        let mut missing = asset.clone();
        missing.status = AssetStatus::MissingMedia;
        project.assets.insert(missing.id.clone(), Arc::new(missing));
        let mut track = Track::new(TrackId::from("audio"), TrackKind::Audio, "Audio");
        track.push_clip(Clip::new_media(
            ClipId::from("tone-clip"),
            AssetId::from("tone"),
            0,
            0,
            500_000,
        ));
        project.push_track(track);
        project
    };
    app.load_project(replacement)?;
    assert_eq!(app.timeline_media.session(), app.project_generation);
    assert_eq!(app.timeline_media.pending_counts(), (0, 0));
    let frame = app.timeline_media.build_gpu_frame(
        &app.snapshot,
        &app.tokens,
        &app.timeline_view.viewport(800.0),
        800.0,
        300.0,
    );
    assert!(frame.peaks.is_none());
    Ok(())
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
                &canvas::Event::Keyboard(iced::keyboard::Event::ModifiersChanged(
                    iced::keyboard::Modifiers::ALT,
                )),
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
    let shortcut = runtime::update::shortcut;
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
    crate::test_support::pause(Duration::from_millis(8));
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
    let cache = canvas::Cache::new();
    let bounds = widget_bounds();
    let program = timeline_program(&app, &cache);
    let mut state = TimelineState::default();
    let start = Point::new(bounds.x + 150.0, bounds.y + 106.0);
    seed_timeline_geometry(&program, &mut state, bounds, start);
    let _ = timeline_mouse_update(
        &program,
        &mut state,
        &canvas::Event::Keyboard(iced::keyboard::Event::ModifiersChanged(
            iced::keyboard::Modifiers::ALT,
        )),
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
    let message = timeline_mouse_update(
        &program,
        &mut state,
        &canvas::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
        bounds,
        end,
    )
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
    let depth = app.engine.undo_depth();

    // Releasing Alt+Drag outside every track must cancel the gesture and release its token.
    let program = timeline_program(&app, &cache);
    let mut state = TimelineState::default();
    seed_timeline_geometry(&program, &mut state, bounds, start);
    let _ = timeline_mouse_update(
        &program,
        &mut state,
        &canvas::Event::Keyboard(iced::keyboard::Event::ModifiersChanged(
            iced::keyboard::Modifiers::ALT,
        )),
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
    let message = timeline_mouse_update(
        &program,
        &mut state,
        &canvas::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
        bounds,
        outside,
    )
    .ok_or("alt cancel release")?
    .0;
    assert_eq!(message, None);
    assert!(
        app.active_interactive_edit().is_none(),
        "cancelled Alt+Drag must clear active_interactive_edit"
    );
    assert_eq!(
        app.engine.undo_depth(),
        depth,
        "cancelled drag must not commit"
    );
    Ok(())
}

#[test]
fn appearance_ui_scale_sets_runtime_theme_scale() -> Result<(), Box<dyn std::error::Error>> {
    let registry = ThemeRegistry::builtin();
    let mut settings = Settings::default();
    settings.appearance.ui_scale = 1.5;
    let tokens = resolve_theme(&registry, &settings);
    assert!((tokens.ui_scale - 1.5).abs() < f32::EPSILON);
    assert!((tokens.metrics.radius_sm - 4.0).abs() < f32::EPSILON);
    let mut app = App::from_settings(settings, registry);
    assert!((app.tokens().ui_scale - 1.5).abs() < f32::EPSILON);
    assert!(app.set_theme("catppuccin-latte"));
    assert!((app.tokens().ui_scale - 1.5).abs() < f32::EPSILON);
    Ok(())
}

#[test]
fn overlay_keeps_track_scroll_state_across_menu_open_and_close()
-> Result<(), Box<dyn std::error::Error>> {
    use iced::advanced::layout;
    use iced::advanced::widget::Tree;
    ensure_test_fonts();
    let renderer = test_renderer()?;
    let mut app = test_app_with_project(many_track_project())?;
    app.show_welcome = false;
    app.fit_timeline();
    let size = iced::Size::new(1100.0, 760.0);
    let mut tree = Tree::new(app.view());
    let scrollable_bounds = {
        let mut element = app.view();
        tree.diff(element.as_widget());
        let node = element.as_widget_mut().layout(
            &mut tree,
            &renderer,
            &layout::Limits::new(iced::Size::ZERO, size),
        );
        let mut probe = ScrollProbe::default();
        element.as_widget_mut().operate(
            &mut tree,
            layout::Layout::new(&node),
            &renderer,
            &mut probe,
        );
        assert_eq!(probe.translation.map(|v| v.y), Some(0.0));
        probe.bounds.ok_or("scrollable bounds")?
    };
    assert!(
        scrollable_bounds.height > 100.0,
        "tracks viewport {}",
        scrollable_bounds.height
    );

    let probe_translation = |app: &App,
                             tree: &mut Tree,
                             renderer: &iced::Renderer,
                             size: iced::Size,
                             set_y: Option<f32>|
     -> Result<(f32, Rectangle), Box<dyn std::error::Error>> {
        let mut element = app.view();
        tree.diff(element.as_widget());
        let node = element.as_widget_mut().layout(
            tree,
            renderer,
            &layout::Limits::new(iced::Size::ZERO, size),
        );
        let mut probe = ScrollProbe {
            set_y,
            ..ScrollProbe::default()
        };
        element
            .as_widget_mut()
            .operate(tree, layout::Layout::new(&node), renderer, &mut probe);
        if set_y.is_some() {
            let mut read = ScrollProbe::default();
            element
                .as_widget_mut()
                .operate(tree, layout::Layout::new(&node), renderer, &mut read);
            return Ok((
                read.translation.ok_or("translation")?.y,
                read.bounds.ok_or("bounds")?,
            ));
        }
        Ok((
            probe.translation.ok_or("translation")?.y,
            probe.bounds.ok_or("bounds")?,
        ))
    };

    let _ = probe_translation(&app, &mut tree, &renderer, size, Some(112.0))?;
    let (scrolled, bounds) = probe_translation(&app, &mut tree, &renderer, size, None)?;
    assert!((scrolled.abs() - 112.0).abs() < 0.5, "scrolled={scrolled}");
    assert_eq!(bounds, scrollable_bounds);

    let _ = app.update(Message::Menu(Point::new(320.0, 560.0), None, None, 0));
    assert!(app.menu.is_some());
    let (menu_open, _) = probe_translation(&app, &mut tree, &renderer, size, None)?;
    assert!(
        (menu_open - scrolled).abs() < 0.5,
        "opening menu reset track scroll: {scrolled} -> {menu_open}"
    );
    let _ = app.update(Message::Action(Action::Close));
    assert!(app.menu.is_none());
    let (menu_closed, _) = probe_translation(&app, &mut tree, &renderer, size, None)?;
    assert!(
        (menu_closed - scrolled).abs() < 0.5,
        "closing menu reset track scroll: {scrolled} -> {menu_closed}"
    );

    let _ = app.update(Message::Action(Action::Export));
    assert!(app.export_modal.is_some());
    let (export_open, _) = probe_translation(&app, &mut tree, &renderer, size, None)?;
    assert!((export_open - scrolled).abs() < 0.5);
    let _ = app.update(Message::Action(Action::Close));
    assert!(app.export_modal.is_none());
    let (export_closed, _) = probe_translation(&app, &mut tree, &renderer, size, None)?;
    assert!((export_closed - scrolled).abs() < 0.5);

    for resized in [
        iced::Size::new(1280.0, 820.0),
        iced::Size::new(850.0, 580.0),
        iced::Size::new(1100.0, 760.0),
    ] {
        let (after_resize, _) = probe_translation(&app, &mut tree, &renderer, resized, None)?;
        assert!(
            (after_resize - scrolled).abs() < 0.5,
            "resizing to {}x{} reset track scroll: {scrolled} -> {after_resize}",
            resized.width,
            resized.height
        );
    }
    Ok(())
}

#[test]
fn compact_layout_keeps_whole_track_meter_ticks_and_elided_title()
-> Result<(), Box<dyn std::error::Error>> {
    use iced::advanced::layout;
    use iced::advanced::widget::Tree;
    ensure_test_fonts();
    let renderer = test_renderer()?;
    let panel_gap = 1.0;
    for (width, height, scale) in [
        (440.0_f32, 400.0_f32, 1.0_f32),
        (640.0, 480.0, 1.5),
        (800.0, 600.0, 1.5),
        (1100.0, 760.0, 1.0),
        (1440.0, 1000.0, 1.0),
    ] {
        let metrics = editor_layout_metrics(iced::Size::new(width, height), scale, panel_gap);
        let min_timeline =
            (crate::timeline::RULER_HEIGHT + crate::timeline::DEFAULT_TRACK_HEIGHT + 28.0) * scale;
        assert!(
            metrics.timeline_height + 0.01 >= min_timeline,
            "{width}x{height}@{scale}: timeline {} < {min_timeline}",
            metrics.timeline_height
        );
        let expected_meter = if width <= 800.0 {
            56.0 * scale
        } else {
            64.0 * scale
        };
        assert_eq!(
            metrics.meter_width, expected_meter,
            "{width}x{height}@{scale}"
        );

        let mut settings = Settings::default();
        settings.appearance.ui_scale = scale;
        let mut app = App::try_from_editor_options(
            EditorOptions {
                project: many_track_project(),
                project_dir: None,
                project_path: None,
                playback: None,
                playback_error: Some("test audio disabled".to_owned()),
            },
            settings,
            ThemeRegistry::builtin(),
        )?;
        app.fit_timeline();
        let size = iced::Size::new(width, height);
        let mut element = app.view();
        let mut tree = Tree::new(&element);
        let node = element.as_widget_mut().layout(
            &mut tree,
            &renderer,
            &layout::Limits::new(iced::Size::ZERO, size),
        );
        let mut scroll_probe = ScrollProbe::default();
        element.as_widget_mut().operate(
            &mut tree,
            layout::Layout::new(&node),
            &renderer,
            &mut scroll_probe,
        );
        let scroll_bounds = scroll_probe.bounds.ok_or("scroll bounds")?;
        assert!(
            scroll_bounds.height + 0.5 >= crate::timeline::DEFAULT_TRACK_HEIGHT * scale,
            "{width}x{height}@{scale}: one whole track must fit, viewport height {} < {}",
            scroll_bounds.height,
            crate::timeline::DEFAULT_TRACK_HEIGHT * scale
        );
        let mut text_probe = TextProbe::default();
        element.as_widget_mut().operate(
            &mut tree,
            layout::Layout::new(&node),
            &renderer,
            &mut text_probe,
        );
        let title_texts: Vec<&str> = text_probe
            .texts
            .iter()
            .map(|(text, _)| text.as_str())
            .filter(|text| text == &"Timeline QA" || text.contains('…') && text.starts_with("Tim"))
            .collect();
        if width <= 640.0 {
            assert!(
                title_texts.iter().any(|text| text.ends_with('…')),
                "{width}x{height}@{scale}: title must elide with ellipsis, got {title_texts:?}"
            );
        } else {
            assert!(
                title_texts.contains(&"Timeline QA"),
                "{width}x{height}@{scale}: full title must fit, got {title_texts:?}"
            );
        }
        let status = app.status_line().ok_or("status line")?;
        assert!(status.0.contains("test audio disabled"));
    }
    Ok(())
}

#[test]
fn transport_status_prefers_preview_errors_and_updates_async()
-> Result<(), Box<dyn std::error::Error>> {
    let mut app = test_app_with_project(Project::new(CanvasSettings::default()))?;
    assert_eq!(
        app.status_line(),
        Some(("Audio unavailable: test audio disabled".to_owned(), false))
    );
    let no_device = App::try_from_editor_options(
        EditorOptions {
            project: Project::new(CanvasSettings::default()),
            project_dir: None,
            project_path: None,
            playback: None,
            playback_error: None,
        },
        Settings::default(),
        ThemeRegistry::builtin(),
    )?;
    assert_eq!(
        no_device.status_line(),
        Some(("Audio: no playback device".to_owned(), false))
    );

    app.preview = Some(Arc::new(ErrorPreviewBackend {
        error: Some("Preview render failed".to_owned()),
    }));
    assert_eq!(
        app.status_line(),
        Some(("Preview render failed".to_owned(), true))
    );
    app.preview_error = Some("GPU device lost: boom".to_owned());
    assert_eq!(
        app.status_line(),
        Some(("GPU device lost: boom".to_owned(), true)),
        "preview_error takes priority over backend current_error and transport"
    );

    let mut async_app = App::try_from_editor_options(
        EditorOptions {
            project: Project::new(CanvasSettings::default()),
            project_dir: None,
            project_path: None,
            playback: None,
            playback_error: None,
        },
        Settings::default(),
        ThemeRegistry::builtin(),
    )?;
    *async_app
        .preview_slot
        .lock()
        .map_err(|_| "preview slot poisoned")? =
        Some(Err("Preview GPU unavailable: async".to_owned()));
    let _ = async_app.update(Message::PreviewInitialized);
    assert_eq!(
        async_app.preview_error(),
        Some("Preview GPU unavailable: async")
    );
    assert_eq!(
        async_app.status_line(),
        Some(("Preview GPU unavailable: async".to_owned(), true))
    );
    *async_app
        .preview_slot
        .lock()
        .map_err(|_| "preview slot poisoned")? =
        Some(Ok(Arc::new(ErrorPreviewBackend { error: None })));
    let _ = async_app.update(Message::PreviewInitialized);
    assert!(async_app.preview_error().is_none());
    assert_eq!(
        async_app.status_line(),
        Some(("Audio: no playback device".to_owned(), false))
    );
    *async_app
        .playback_slot
        .lock()
        .map_err(|_| "playback slot poisoned")? =
        Some(Err("deferred device unavailable".to_owned()));
    let _ = async_app.update(Message::PlaybackInitialized);
    assert_eq!(
        async_app.status_line(),
        Some((
            "Audio unavailable: deferred device unavailable".to_owned(),
            false
        ))
    );
    Ok(())
}

#[test]
fn history_panel_renders_ui_and_mcp_bracketed_badges_across_undo()
-> Result<(), Box<dyn std::error::Error>> {
    use iced::advanced::layout;
    use iced::advanced::widget::Tree;
    ensure_test_fonts();
    let renderer = test_renderer()?;
    let mut app = test_app_with_project(Project::new(CanvasSettings::default()))?;
    app.apply_transaction(Transaction::new(
        "human edit",
        EditSource::Human,
        vec![EditCommand::AddTrack {
            track: Track::new(TrackId::from("t-ui"), TrackKind::Video, "UI"),
        }],
    ))?;
    app.apply_transaction(Transaction::new(
        "agent edit",
        EditSource::Agent,
        vec![EditCommand::AddTrack {
            track: Track::new(TrackId::from("t-mcp"), TrackKind::Video, "MCP"),
        }],
    ))?;
    let _ = app.update(Message::SetLeftTab(LeftTab::History));
    let collect_labels = |app: &App| -> Result<Vec<String>, Box<dyn std::error::Error>> {
        let mut element = app.view();
        let mut tree = Tree::new(&element);
        let node = element.as_widget_mut().layout(
            &mut tree,
            &renderer,
            &layout::Limits::new(iced::Size::ZERO, iced::Size::new(1280.0, 800.0)),
        );
        let mut probe = TextProbe::default();
        element.as_widget_mut().operate(
            &mut tree,
            layout::Layout::new(&node),
            &renderer,
            &mut probe,
        );
        Ok(probe.texts.into_iter().map(|(text, _)| text).collect())
    };
    let labels = collect_labels(&app)?;
    assert!(labels.iter().any(|text| text == "[UI]"), "{labels:?}");
    assert!(labels.iter().any(|text| text == "[MCP]"), "{labels:?}");
    assert!(labels.iter().any(|text| text == "human edit"), "{labels:?}");
    assert!(labels.iter().any(|text| text == "agent edit"), "{labels:?}");

    app.undo()?;
    let labels = collect_labels(&app)?;
    assert!(labels.iter().any(|text| text == "[UI]"), "{labels:?}");
    assert!(labels.iter().any(|text| text == "[MCP]"), "{labels:?}");
    Ok(())
}

#[test]
fn preview_failure_draws_visible_fallback_with_error_text() -> Result<(), Box<dyn std::error::Error>>
{
    use iced::advanced::layout;
    use iced::advanced::widget::Tree;
    ensure_test_fonts();
    let renderer = test_renderer()?;
    let mut app = test_app_with_project(widget_project())?;
    app.preview = Some(Arc::new(ErrorPreviewBackend {
        error: Some("decoder failed at frame 7".to_owned()),
    }));
    let mut element = app.view();
    let mut tree = Tree::new(&element);
    let node = element.as_widget_mut().layout(
        &mut tree,
        &renderer,
        &layout::Limits::new(iced::Size::ZERO, iced::Size::new(1280.0, 800.0)),
    );
    let mut probe = TextProbe::default();
    element
        .as_widget_mut()
        .operate(&mut tree, layout::Layout::new(&node), &renderer, &mut probe);
    let texts: Vec<&str> = probe.texts.iter().map(|(text, _)| text.as_str()).collect();
    assert!(
        texts.contains(&"Preview unavailable"),
        "missing fallback title: {texts:?}"
    );
    assert!(
        texts.iter().any(|text| text.contains("decoder failed")),
        "missing fallback error text: {texts:?}"
    );
    Ok(())
}

#[test]
fn header_menu_offers_rename_and_backspace_edits_name_instead_of_deleting_clip()
-> Result<(), Box<dyn std::error::Error>> {
    use iced::advanced::layout;
    use iced::advanced::widget::Tree;
    use iced::advanced::widget::operation::focusable;
    use iced::advanced::widget::operation::text_input as text_input_op;
    use iced::keyboard::key::{Code, Named, Physical};
    use iced::keyboard::{Event as KeyEvent, Key, Location, Modifiers};
    ensure_test_fonts();
    let renderer = test_renderer()?;
    let mut app = test_app_with_project(widget_project())?;
    let track_id = TrackId::from("t1");
    let clip_id = ClipId::from("a");
    app.selected_clips = BTreeSet::from([clip_id.clone()]);
    let menu_id = track_id.clone();
    let _ = app.update(Message::Menu(
        Point::new(60.0, 120.0),
        None,
        Some(menu_id),
        0,
    ));
    let size = iced::Size::new(1100.0, 760.0);
    {
        let mut element = app.view();
        let mut tree = Tree::new(&element);
        let node = element.as_widget_mut().layout(
            &mut tree,
            &renderer,
            &layout::Limits::new(iced::Size::ZERO, size),
        );
        let mut texts = TextProbe::default();
        element.as_widget_mut().operate(
            &mut tree,
            layout::Layout::new(&node),
            &renderer,
            &mut texts,
        );
        assert!(
            texts.texts.iter().any(|(text, _)| text == "Rename Track"),
            "header context menu must include Rename Track"
        );
    }
    let _ = app.update(Message::Action(Action::Close));

    let input_id = headers::track_name_input_id(&track_id);
    let _ = app.update(Message::BeginRename(track_id.clone()));
    assert!(app.menu.is_none());
    let expected_name = app
        .snapshot()
        .project()
        .find_track(&track_id)
        .ok_or("track")?
        .1
        .name
        .clone();
    assert_eq!(app.rename, Some((track_id.clone(), expected_name.clone())));

    // Focus the stable track-name input directly on the widget tree. With
    // rename state cleared, a leaked Backspace/Delete shortcut would remove the
    // selected clip; the focused text input must capture both Backspace at the
    // start of the name and Backspace over a selection, publishing only Rename.
    app.rename = None;
    let key_event = iced::Event::Keyboard(KeyEvent::KeyPressed {
        key: Key::Named(Named::Backspace),
        modified_key: Key::Named(Named::Backspace),
        physical_key: Physical::Code(Code::Backspace),
        location: Location::Standard,
        modifiers: Modifiers::NONE,
        text: None,
        repeat: false,
    });
    let (captured, messages) = {
        let mut element = app.view();
        let mut tree = Tree::new(&element);
        let node = element.as_widget_mut().layout(
            &mut tree,
            &renderer,
            &layout::Limits::new(iced::Size::ZERO, size),
        );
        let mut focus = focusable::focus::<()>(input_id.clone());
        element.as_widget_mut().operate(
            &mut tree,
            layout::Layout::new(&node),
            &renderer,
            &mut focus,
        );
        let mut move_front = text_input_op::move_cursor_to_front::<()>(input_id.clone());
        element.as_widget_mut().operate(
            &mut tree,
            layout::Layout::new(&node),
            &renderer,
            &mut move_front,
        );
        let mut messages = Vec::new();
        let mut captured = false;
        let send_backspace = |element: &mut Element<'_, Message>,
                              tree: &mut Tree,
                              node: &layout::Node,
                              messages: &mut Vec<Message>|
         -> bool {
            let mut shell = iced::advanced::Shell::new(messages);
            element.as_widget_mut().update(
                tree,
                &key_event,
                layout::Layout::new(node),
                mouse::Cursor::Available(Point::new(100.0, 100.0)),
                &renderer,
                &mut iced::advanced::clipboard::Null,
                &mut shell,
                &Rectangle::new(Point::ORIGIN, size),
            );
            shell.is_event_captured()
        };
        captured |= send_backspace(&mut element, &mut tree, &node, &mut messages);
        let mut select_all = text_input_op::select_all::<()>(input_id);
        element.as_widget_mut().operate(
            &mut tree,
            layout::Layout::new(&node),
            &renderer,
            &mut select_all,
        );
        captured |= send_backspace(&mut element, &mut tree, &node, &mut messages);
        (captured, messages)
    };
    assert!(captured);
    assert_eq!(
        messages,
        vec![
            Message::Rename(track_id.clone(), expected_name),
            Message::Rename(track_id.clone(), String::new()),
        ],
        "focused name input must consume Backspace as text editing"
    );
    let shortcut = if captured {
        None
    } else {
        runtime::update::shortcut(key_event.clone())
    };
    assert_eq!(shortcut, None);
    assert_eq!(
        runtime::update::shortcut(key_event),
        Some(Message::Action(Action::Delete)),
        "raw Backspace is still a global Delete shortcut when Ignored"
    );
    for message in messages {
        let _ = app.update(message);
    }
    assert_eq!(app.snapshot().project().timeline.tracks[0].clips.len(), 1);
    assert_eq!(
        app.snapshot().project().timeline.tracks[0].clips[0].id,
        clip_id
    );
    assert_eq!(app.engine.undo_depth(), 0);
    assert_eq!(app.rename, Some((track_id, String::new())));
    Ok(())
}

#[test]
fn rename_focus_tracks_first_click_blurs_on_outside_click_and_escape()
-> Result<(), Box<dyn std::error::Error>> {
    use iced::advanced::widget::Tree;
    use iced::keyboard::key::{Code, Named, Physical};
    use iced::keyboard::{Event as KeyEvent, Key, Location, Modifiers};
    ensure_test_fonts();
    let renderer = test_renderer()?;
    let size = iced::Size::new(1100.0, 760.0);
    let track_id = TrackId::from("t1");

    for label in ["Play", "Loop", "Select", "+", "Fit"] {
        let mut app = test_app_with_project(video_project_with_work_area())?;
        let before_span = app.timeline_view().span_us;
        let mut tree = Tree::new(app.view());
        focus_track_name_by_click(&mut app, &mut tree, &renderer, size)?;
        let point = {
            let (mut element, node) = mount_view(&app, &mut tree, &renderer, size);
            let mut probe = TextProbe::default();
            element.as_widget_mut().operate(
                &mut tree,
                iced::advanced::Layout::new(&node),
                &renderer,
                &mut probe,
            );
            let (_, bounds) = probe
                .texts
                .iter()
                .find(|(text, _)| text == label)
                .ok_or_else(|| format!("missing button label {label}"))?;
            Point::new(
                bounds.x + bounds.width / 2.0,
                bounds.y + bounds.height / 2.0,
            )
        };
        let cursor = mouse::Cursor::Available(point);
        let (messages, _) = {
            let (mut element, node) = mount_view(&app, &mut tree, &renderer, size);
            dispatch_view_event(
                &mut element,
                &mut tree,
                &node,
                &renderer,
                size,
                cursor,
                &iced::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)),
            )
        };
        assert!(
            messages.iter().any(|message| matches!(
                message,
                Message::RenameFocus {
                    track_id: id,
                    focused: false
                } if id == &track_id
            )),
            "clicking {label} must blur the name input: {messages:?}"
        );
        apply_messages(&mut app, messages);
        assert!(app.rename_focus.is_none(), "focus after clicking {label}");
        assert!(app.rename.is_none(), "draft after clicking {label}");
        let (messages, _) = {
            let (mut element, node) = mount_view(&app, &mut tree, &renderer, size);
            dispatch_view_event(
                &mut element,
                &mut tree,
                &node,
                &renderer,
                size,
                cursor,
                &iced::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
            )
        };
        apply_messages(&mut app, messages);
        match label {
            "Play" => {
                assert!(
                    app.transport.is_playing(),
                    "Play button must work after blur"
                );
                app.transport.pause();
            }
            "Loop" => assert!(app.transport.loop_enabled()),
            "Select" => assert_eq!(app.timeline_tool, TimelineTool::Move),
            "+" => assert!(app.timeline_view().span_us < before_span),
            "Fit" => assert_eq!(app.timeline_view().span_us, before_span),
            _ => {}
        }
    }

    // Clicking the player also blurs the rename field.
    {
        let mut app = test_app_with_project(video_project_with_work_area())?;
        let mut tree = Tree::new(app.view());
        focus_track_name_by_click(&mut app, &mut tree, &renderer, size)?;
        let point = Point::new(550.0, 180.0);
        let (messages, _) = {
            let (mut element, node) = mount_view(&app, &mut tree, &renderer, size);
            dispatch_view_event(
                &mut element,
                &mut tree,
                &node,
                &renderer,
                size,
                mouse::Cursor::Available(point),
                &iced::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)),
            )
        };
        assert!(messages.iter().any(|message| matches!(
            message,
            Message::RenameFocus {
                track_id: id,
                focused: false
            } if id == &track_id
        )));
        apply_messages(&mut app, messages);
        assert!(app.rename_focus.is_none());
        assert!(app.rename.is_none());
    }

    // Escape is captured by the focused input, unfocuses it and reports blur.
    {
        let mut app = test_app_with_project(video_project_with_work_area())?;
        let mut tree = Tree::new(app.view());
        focus_track_name_by_click(&mut app, &mut tree, &renderer, size)?;
        let escape = iced::Event::Keyboard(KeyEvent::KeyPressed {
            key: Key::Named(Named::Escape),
            modified_key: Key::Named(Named::Escape),
            physical_key: Physical::Code(Code::Escape),
            location: Location::Standard,
            modifiers: Modifiers::NONE,
            text: None,
            repeat: false,
        });
        let (messages, captured) = {
            let (mut element, node) = mount_view(&app, &mut tree, &renderer, size);
            dispatch_view_event(
                &mut element,
                &mut tree,
                &node,
                &renderer,
                size,
                mouse::Cursor::Unavailable,
                &escape,
            )
        };
        assert!(captured);
        assert!(messages.iter().any(|message| matches!(
            message,
            Message::RenameFocus {
                track_id: id,
                focused: false
            } if id == &track_id
        )));
        apply_messages(&mut app, messages);
        assert!(app.rename_focus.is_none());
        assert!(app.rename.is_none());
    }
    Ok(())
}

#[test]
fn rename_focus_blocks_shortcuts_until_blur_then_restores_them()
-> Result<(), Box<dyn std::error::Error>> {
    use iced::advanced::widget::Tree;
    ensure_test_fonts();
    let renderer = test_renderer()?;
    let size = iced::Size::new(1100.0, 760.0);
    let track_id = TrackId::from("t1");
    let mut app = test_app_with_project(video_project_with_work_area())?;
    app.selected_clips = BTreeSet::from([ClipId::from("a")]);
    app.action(Action::Toggle);
    assert_eq!(app.engine.undo_depth(), 1);
    assert!(!app.snapshot().project().timeline.tracks[0].clips[0].enabled);
    let before_revision = app.snapshot().revision();
    let before_project = app.snapshot().project().clone();
    let mut tree = Tree::new(app.view());
    focus_track_name_by_click(&mut app, &mut tree, &renderer, size)?;
    for message in [
        Message::Undo,
        Message::Redo,
        Message::Action(Action::Clear),
        Message::Action(Action::Delete),
        Message::Action(Action::Toggle),
        Message::Action(Action::Copy),
    ] {
        let _ = app.update(message);
        assert_eq!(app.snapshot().revision(), before_revision);
        assert_eq!(app.snapshot().project(), &before_project);
        assert_eq!(app.engine.undo_depth(), 1);
        assert_eq!(app.rename_focus, Some(track_id.clone()));
    }
    let (messages, _) = {
        let (mut element, node) = mount_view(&app, &mut tree, &renderer, size);
        dispatch_view_event(
            &mut element,
            &mut tree,
            &node,
            &renderer,
            size,
            mouse::Cursor::Available(Point::new(550.0, 180.0)),
            &iced::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)),
        )
    };
    apply_messages(&mut app, messages);
    assert!(app.rename_focus.is_none());
    assert!(app.rename.is_none());

    let _ = app.update(Message::Undo);
    assert_eq!(app.engine.undo_depth(), 0);
    assert!(app.snapshot().project().timeline.tracks[0].clips[0].enabled);
    let _ = app.update(Message::Redo);
    assert_eq!(app.engine.undo_depth(), 1);
    assert!(!app.snapshot().project().timeline.tracks[0].clips[0].enabled);
    let _ = app.update(Message::Action(Action::Clear));
    assert!(app.snapshot().project().timeline.work_area.is_none());
    Ok(())
}
