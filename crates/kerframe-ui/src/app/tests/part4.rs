//! Test group.

use super::*;

#[test]
fn right_click_in_focused_track_name_clears_focus_before_menu()
-> Result<(), Box<dyn std::error::Error>> {
    use iced::advanced::layout;
    use iced::advanced::widget::Tree;
    use iced::futures::StreamExt;
    ensure_test_fonts();
    let renderer = test_renderer()?;
    let size = iced::Size::new(1100.0, 760.0);
    let track_id = TrackId::from("t1");
    let mut app = test_app_with_project(video_project_with_work_area())?;
    let mut tree = Tree::new(app.view());
    focus_track_name_by_click(&mut app, &mut tree, &renderer, size)?;
    let input_id = headers::track_name_input_id(&track_id);
    let click = {
        let (mut element, node) = mount_view(&app, &mut tree, &renderer, size);
        let mut probe = FocusBoundsProbe {
            target: input_id.clone(),
            bounds: None,
        };
        element.as_widget_mut().operate(
            &mut tree,
            layout::Layout::new(&node),
            &renderer,
            &mut probe,
        );
        let bounds = probe.bounds.ok_or("rename input bounds")?;
        Point::new(
            bounds.x + bounds.width / 2.0,
            bounds.y + bounds.height / 2.0,
        )
    };
    let (messages, _) = {
        let (mut element, node) = mount_view(&app, &mut tree, &renderer, size);
        dispatch_view_event(
            &mut element,
            &mut tree,
            &node,
            &renderer,
            size,
            mouse::Cursor::Available(click),
            &iced::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Right)),
        )
    };
    assert!(
        messages
            .iter()
            .any(|message| matches!(message, Message::Menu(..))),
        "right click inside the name field must still open the header menu: {messages:?}"
    );
    let mut tasks = Vec::new();
    for message in messages {
        tasks.push(app.update(message));
    }
    assert!(app.menu.is_some());
    assert!(app.rename_focus.is_none());
    assert!(app.rename.is_none());

    struct FocusStateProbe {
        target: iced::widget::Id,
        focused: bool,
    }
    impl iced::advanced::widget::Operation for FocusStateProbe {
        fn traverse(
            &mut self,
            operate: &mut dyn FnMut(&mut dyn iced::advanced::widget::Operation),
        ) {
            operate(self);
        }
        fn focusable(
            &mut self,
            id: Option<&iced::widget::Id>,
            _bounds: Rectangle,
            state: &mut dyn iced::advanced::widget::operation::Focusable,
        ) {
            if id == Some(&self.target) {
                self.focused = state.is_focused();
            }
        }
    }

    let (mut element, node) = mount_view(&app, &mut tree, &renderer, size);
    for task in tasks {
        let Some(mut stream) = iced_runtime::task::into_stream(task) else {
            continue;
        };
        while let Some(action) = pollster::block_on(stream.next()) {
            if let iced_runtime::Action::Widget(mut operation) = action {
                element.as_widget_mut().operate(
                    &mut tree,
                    layout::Layout::new(&node),
                    &renderer,
                    &mut *operation,
                );
            }
        }
    }
    let mut focus = FocusStateProbe {
        target: input_id,
        focused: true,
    };
    element
        .as_widget_mut()
        .operate(&mut tree, layout::Layout::new(&node), &renderer, &mut focus);
    assert!(
        !focus.focused,
        "opening the menu must unfocus the name input"
    );
    Ok(())
}

#[test]
fn enter_commits_rename_unfocuses_input_and_restores_shortcuts()
-> Result<(), Box<dyn std::error::Error>> {
    use iced::advanced::layout;
    use iced::advanced::widget::Tree;
    use iced::futures::StreamExt;
    use iced::keyboard::key::{Code, Named, Physical};
    use iced::keyboard::{Event as KeyEvent, Key, Location, Modifiers};
    ensure_test_fonts();
    let renderer = test_renderer()?;
    let size = iced::Size::new(1100.0, 760.0);
    let track_id = TrackId::from("t1");
    let mut app = test_app_with_project(video_project_with_work_area())?;
    let mut tree = Tree::new(app.view());
    focus_track_name_by_click(&mut app, &mut tree, &renderer, size)?;
    let _ = app.update(Message::Rename(track_id.clone(), "Renamed".into()));
    let enter = iced::Event::Keyboard(KeyEvent::KeyPressed {
        key: Key::Named(Named::Enter),
        modified_key: Key::Named(Named::Enter),
        physical_key: Physical::Code(Code::Enter),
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
            &enter,
        )
    };
    assert!(captured);
    assert!(messages.iter().any(|message| matches!(
        message,
        Message::Property(change)
            if matches!(**change, PropertyChange::TrackName { .. })
    )));
    let mut tasks = Vec::new();
    for message in messages {
        tasks.push(app.update(message));
    }
    assert!(app.rename.is_none());
    assert!(app.rename_focus.is_none());
    assert_eq!(
        app.snapshot()
            .project()
            .find_track(&track_id)
            .ok_or("track")?
            .1
            .name,
        "Renamed"
    );

    struct FocusStateProbe {
        target: iced::widget::Id,
        focused: bool,
    }
    impl iced::advanced::widget::Operation for FocusStateProbe {
        fn traverse(
            &mut self,
            operate: &mut dyn FnMut(&mut dyn iced::advanced::widget::Operation),
        ) {
            operate(self);
        }
        fn focusable(
            &mut self,
            id: Option<&iced::widget::Id>,
            _bounds: Rectangle,
            state: &mut dyn iced::advanced::widget::operation::Focusable,
        ) {
            if id == Some(&self.target) {
                self.focused = state.is_focused();
            }
        }
    }

    let (mut element, node) = mount_view(&app, &mut tree, &renderer, size);
    for task in tasks {
        let Some(mut stream) = iced_runtime::task::into_stream(task) else {
            continue;
        };
        while let Some(action) = pollster::block_on(stream.next()) {
            if let iced_runtime::Action::Widget(mut operation) = action {
                element.as_widget_mut().operate(
                    &mut tree,
                    layout::Layout::new(&node),
                    &renderer,
                    &mut *operation,
                );
            }
        }
    }
    let mut probe = FocusStateProbe {
        target: headers::track_name_input_id(&track_id),
        focused: true,
    };
    element
        .as_widget_mut()
        .operate(&mut tree, layout::Layout::new(&node), &renderer, &mut probe);
    assert!(!probe.focused, "Enter must unfocus the track name input");
    drop(element);

    let revision = app.snapshot().revision();
    let _ = app.update(Message::Undo);
    assert_eq!(app.snapshot().revision(), revision + 1);
    assert_eq!(
        app.snapshot()
            .project()
            .find_track(&track_id)
            .ok_or("track after undo")?
            .1
            .name,
        "t1"
    );
    assert!(app.snapshot().project().timeline.work_area.is_some());
    let _ = app.update(Message::Action(Action::Clear));
    assert!(app.snapshot().project().timeline.work_area.is_none());
    Ok(())
}

#[test]
fn begin_rename_cursor_move_before_focus_task_keeps_draft() -> Result<(), Box<dyn std::error::Error>>
{
    use iced::advanced::widget::Tree;
    ensure_test_fonts();
    let renderer = test_renderer()?;
    let size = iced::Size::new(1100.0, 760.0);
    let track_id = TrackId::from("t1");
    let mut app = test_app_with_project(video_project_with_work_area())?;
    let mut tree = Tree::new(app.view());
    let _ = app.update(Message::BeginRename(track_id.clone()));
    assert_eq!(app.rename_focus, Some(track_id.clone()));
    assert!(app.rename.is_some());
    let events = [
        iced::Event::Mouse(mouse::Event::CursorMoved {
            position: Point::new(550.0, 300.0),
        }),
        iced::Event::Window(iced::window::Event::RedrawRequested(Instant::now())),
    ];
    for event in events {
        let (messages, _) = {
            let (mut element, node) = mount_view(&app, &mut tree, &renderer, size);
            dispatch_view_event(
                &mut element,
                &mut tree,
                &node,
                &renderer,
                size,
                mouse::Cursor::Available(Point::new(550.0, 300.0)),
                &event,
            )
        };
        assert!(
            !messages
                .iter()
                .any(|message| matches!(message, Message::RenameFocus { focused: false, .. })),
            "events before the async focus task must not cancel BeginRename: {messages:?}"
        );
        apply_messages(&mut app, messages);
        assert_eq!(app.rename_focus, Some(track_id.clone()));
        assert!(app.rename.is_some());
    }
    Ok(())
}

#[tokio::test]
async fn ruler_click_after_end_restores_status_and_notifies_stream()
-> Result<(), Box<dyn std::error::Error>> {
    use iced::futures::StreamExt;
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
    assert!(transport.apply_playback_event(kerframe_audio::PlaybackEvent::EndOfInput));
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
        &canvas::Event::Keyboard(iced::keyboard::Event::ModifiersChanged(
            iced::keyboard::Modifiers::ALT,
        )),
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

#[test]
fn transient_action_errors_do_not_reserve_editor_layout_space() {
    for size in [
        iced::Size::new(1280.0, 800.0),
        iced::Size::new(440.0, 400.0),
    ] {
        let metrics = editor_layout_metrics(size, 1.0, 1.0);
        let min_timeline = crate::timeline::RULER_HEIGHT
            + crate::timeline::DEFAULT_TRACK_HEIGHT
            + headers::FOOTER_HEIGHT;
        assert!(
            metrics.timeline_height + 0.01 >= min_timeline,
            "{size:?}: timeline {} < {min_timeline}",
            metrics.timeline_height
        );
    }
}

#[test]
fn appearance_toggles_are_wired_to_timeline_media_and_badges()
-> Result<(), Box<dyn std::error::Error>> {
    use kerframe_core::{Asset, AssetKind, AssetMetadata};
    let mut project = Project::new(CanvasSettings {
        width: 320,
        height: 180,
        ..CanvasSettings::default()
    });
    let asset = Asset::new(
        AssetId::from("video"),
        AssetKind::Video,
        "clip.mp4",
        "",
        AssetMetadata {
            duration_us: 2_000_000,
            width: 320,
            height: 180,
            ..AssetMetadata::default()
        },
    );
    project
        .assets
        .insert(asset.id.clone(), Arc::new(asset.clone()));
    let mut track = Track::new(TrackId::from("v1"), TrackKind::Video, "V1");
    track.push_clip(Clip::new_media(
        ClipId::from("clip"),
        asset.id,
        0,
        0,
        2_000_000,
    ));
    project.push_track(track);
    let mut settings = Settings::default();
    settings.appearance.show_timeline_thumbnails = false;
    settings.appearance.show_clip_badges = false;
    let mut app = App::try_from_editor_options(
        EditorOptions {
            project: project.clone(),
            project_dir: None,
            project_path: None,
            playback: None,
            playback_error: Some("test audio disabled".to_owned()),
        },
        settings,
        ThemeRegistry::builtin(),
    )?;
    let _ = app.update(Message::TimelineBounds {
        width: 800.0,
        height: 300.0,
    });
    assert_eq!(
        app.timeline_media.pending_counts().1,
        0,
        "thumbnails must stay disabled when appearance.show_timeline_thumbnails is false"
    );
    assert!(!app.settings().appearance.show_clip_badges);
    // The tracks program receives the appearance flags from App::view.
    let cache = canvas::Cache::new();
    let snapshot = Arc::new(ProjectSnapshot::new(0, project));
    let program = TimelineProgram::new(
        snapshot,
        app.tokens().clone(),
        &app.timeline_view().viewport(800.0),
        Arc::new(|| 0),
        Arc::new(|| false),
        &cache,
    );
    assert!(program.shows_clip_badges());
    assert!(!program.with_clip_badges(false).shows_clip_badges());
    Ok(())
}
#[test]
fn multi_selection_shift_ctrl_marquee_and_group_operations_use_one_transaction()
-> Result<(), Box<dyn std::error::Error>> {
    let project = project_with_clips(
        Rational::new(30, 1),
        &[
            ("a", 1_000_000, 1_000_000),
            ("b", 2_500_000, 1_000_000),
            ("c", 4_000_000, 1_000_000),
        ],
    );
    let mut app = test_app_with_project(project)?;
    let cache = canvas::Cache::new();
    let bounds = widget_bounds();
    let viewport = app.timeline_view().viewport(bounds.width);
    let point =
        |time_us: TimeUs| Point::new(bounds.x + viewport.time_to_x(time_us), bounds.y + 50.0);
    let program = timeline_program(&app, &cache);
    let mut state = TimelineState::default();
    seed_timeline_geometry(&program, &mut state, bounds, point(1_200_000));
    // Plain click selects one clip and establishes the range anchor.
    let (message, _) =
        timeline_press(&program, &mut state, bounds, point(1_200_000)).ok_or("plain press")?;
    assert!(message.is_none());
    let (message, _) = timeline_mouse_update(
        &program,
        &mut state,
        &canvas::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
        bounds,
        point(1_200_000),
    )
    .ok_or("release")?;
    assert_eq!(message, Some(Message::Select(Some(ClipId::from("a")))));
    let _ = app.update(message.ok_or("select")?);
    assert_eq!(app.selected_clips, BTreeSet::from([ClipId::from("a")]));
    // Shift-click selects the contiguous range from the anchor.
    let _ = timeline_mouse_update(
        &program,
        &mut state,
        &canvas::Event::Keyboard(iced::keyboard::Event::ModifiersChanged(
            iced::keyboard::Modifiers::SHIFT,
        )),
        bounds,
        point(4_200_000),
    );
    let (message, _) =
        timeline_press(&program, &mut state, bounds, point(4_200_000)).ok_or("shift press")?;
    assert_eq!(message, Some(Message::SelectRange(ClipId::from("c"))));
    let _ = app.update(message.ok_or("range")?);
    assert_eq!(
        app.selected_clips,
        BTreeSet::from([ClipId::from("a"), ClipId::from("b"), ClipId::from("c"),])
    );
    // Ctrl-click toggles a single clip without discarding the rest.
    let _ = timeline_mouse_update(
        &program,
        &mut state,
        &canvas::Event::Keyboard(iced::keyboard::Event::ModifiersChanged(
            iced::keyboard::Modifiers::CTRL,
        )),
        bounds,
        point(2_700_000),
    );
    let (message, _) =
        timeline_press(&program, &mut state, bounds, point(2_700_000)).ok_or("ctrl press")?;
    assert_eq!(message, Some(Message::SelectToggle(ClipId::from("b"))));
    let _ = app.update(message.ok_or("toggle")?);
    assert_eq!(
        app.selected_clips,
        BTreeSet::from([ClipId::from("a"), ClipId::from("c")])
    );

    // Group toggle and delete are single transactions over the selection.
    app.action(Action::Toggle);
    assert_eq!(app.engine.undo_depth(), 1);
    let snapshot = app.snapshot();
    let track = &snapshot.project().timeline.tracks[0];
    assert!(!track.clips[0].enabled);
    assert!(track.clips[1].enabled);
    assert!(!track.clips[2].enabled);
    app.undo()?;
    app.action(Action::Delete);
    assert_eq!(app.engine.undo_depth(), 1);
    let snapshot = app.snapshot();
    let remaining = &snapshot.project().timeline.tracks[0].clips;
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].id, ClipId::from("b"));
    app.undo()?;
    assert_eq!(app.snapshot().project().timeline.tracks[0].clips.len(), 3);

    // Marquee drag on empty track space publishes only on release and selects intersections.
    app.set_timeline_tool(TimelineTool::Move);
    let program = timeline_program(&app, &cache);
    let mut state = TimelineState::default();
    let start = Point::new(bounds.x + viewport.time_to_x(500_000), bounds.y + 50.0);
    let end = Point::new(bounds.x + viewport.time_to_x(3_200_000), bounds.y + 60.0);
    seed_timeline_geometry(&program, &mut state, bounds, start);
    let (message, status) =
        timeline_press(&program, &mut state, bounds, start).ok_or("marquee press")?;
    assert_eq!(message, None);
    assert_eq!(status, iced::event::Status::Captured);
    let (message, status) =
        timeline_mouse_update(&program, &mut state, &move_drag_event(end), bounds, end)
            .ok_or("marquee move")?;
    assert_eq!(message, None, "motion must not publish App messages");
    assert_eq!(status, iced::event::Status::Captured);
    let _ = timeline_redraw(&program, &mut state, bounds, end);
    let (message, _) = timeline_mouse_update(
        &program,
        &mut state,
        &canvas::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
        bounds,
        end,
    )
    .ok_or("marquee release")?;
    let Some(Message::SelectMany(ids, false)) = message else {
        panic!("expected box selection, got {message:?}");
    };
    assert_eq!(
        ids.into_iter().collect::<BTreeSet<_>>(),
        BTreeSet::from([ClipId::from("a"), ClipId::from("b")])
    );
    assert_eq!(app.engine.undo_depth(), 0);
    Ok(())
}

#[test]
fn group_move_commits_selected_clips_in_one_transaction_on_mouse_up()
-> Result<(), Box<dyn std::error::Error>> {
    let project = project_with_clips(
        Rational::new(30, 1),
        &[("a", 1_000_000, 1_000_000), ("b", 3_000_000, 1_000_000)],
    );
    let mut app = test_app_with_project(project)?;
    app.selected_clips = BTreeSet::from([ClipId::from("a"), ClipId::from("b")]);
    app.selection_anchor = Some(ClipId::from("a"));
    app.set_timeline_tool(TimelineTool::Move);
    let cache = canvas::Cache::new();
    let bounds = widget_bounds();
    let program = timeline_program(&app, &cache);
    let viewport = app.timeline_view().viewport(bounds.width);
    let start = Point::new(bounds.x + viewport.time_to_x(1_200_000), bounds.y + 50.0);
    let end = Point::new(bounds.x + viewport.time_to_x(1_700_000), bounds.y + 50.0);
    let mut state = TimelineState::default();
    seed_timeline_geometry(&program, &mut state, bounds, start);
    let (message, _) =
        timeline_press(&program, &mut state, bounds, start).ok_or("group move press")?;
    assert_eq!(message, None);
    let (message, status) =
        timeline_mouse_update(&program, &mut state, &move_drag_event(end), bounds, end)
            .ok_or("group move motion")?;
    assert_eq!(message, None);
    assert_eq!(status, iced::event::Status::Captured);
    let _ = timeline_redraw(&program, &mut state, bounds, end);
    let (message, _) = timeline_mouse_update(
        &program,
        &mut state,
        &canvas::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
        bounds,
        end,
    )
    .ok_or("group move release")?;
    let Some(Message::MoveClips(identity, revision, commands)) = message else {
        panic!("expected group move, got {message:?}");
    };
    assert_eq!(identity, app.snapshot().identity());
    assert_eq!(revision, app.snapshot().revision());
    assert_eq!(commands.len(), 2);
    let _ = app.update(Message::MoveClips(identity, revision, commands));
    assert_eq!(app.engine.undo_depth(), 1);
    assert!(app.action_error().is_none());
    let snapshot = app.snapshot();
    let clips = &snapshot.project().timeline.tracks[0].clips;
    assert_eq!(clips[0].timeline_start, 1_500_000);
    assert_eq!(clips[1].timeline_start, 3_500_000);
    app.undo()?;
    let snapshot = app.snapshot();
    let clips = &snapshot.project().timeline.tracks[0].clips;
    assert_eq!(clips[0].timeline_start, 1_000_000);
    assert_eq!(clips[1].timeline_start, 3_000_000);
    Ok(())
}

#[test]
fn copy_paste_attributes_preserves_keyframes_and_new_effect_ids_in_one_transaction()
-> Result<(), Box<dyn std::error::Error>> {
    use kerframe_core::{Animated, AudioChannelMode, Effect, EffectId, EffectKind, Keyframe, Vec2};
    let mut project = project_with_clips(
        Rational::new(30, 1),
        &[
            ("a", 1_000_000, 2_000_000),
            ("b", 3_500_000, 2_000_000),
            ("c", 6_000_000, 2_000_000),
        ],
    );
    {
        let track = Arc::make_mut(&mut project.timeline.tracks[0]);
        let source = Arc::make_mut(&mut track.clips[0]);
        source.transform.position = Animated::Keyframed(vec![
            Keyframe::new(0, Vec2::new(0.2, 0.1), Default::default()),
            Keyframe::new(1_000_000, Vec2::new(-0.2, 0.3), Default::default()),
        ]);
        source.transform.opacity = Animated::Keyframed(vec![
            Keyframe::new(0, 0.4, Default::default()),
            Keyframe::new(1_500_000, 1.0, Default::default()),
        ]);
        source.crop.left = 0.125;
        source.layer_params.corner_radius = Animated::Static(0.2);
        source.video_fade_in_us = 200_000;
        source.video_fade_out_us = 350_000;
        source.audio.volume = Animated::Static(0.5);
        source.audio.pan = -0.25;
        source.audio.fade_in_us = 100_000;
        source.audio.fade_out_us = 150_000;
        source.audio.channel_mode = AudioChannelMode::MonoMix;
        source.effects.push(Effect::new(
            EffectId::from("grade"),
            EffectKind::color_grade(),
        ));
    }
    let mut app = test_app_with_project(project)?;
    app.selected_clips = BTreeSet::from([ClipId::from("a")]);
    app.selection_anchor = Some(ClipId::from("a"));
    assert!(app.copy_clip_attributes());
    assert_eq!(app.engine.undo_depth(), 0);
    app.selected_clips = BTreeSet::from([ClipId::from("b"), ClipId::from("c")]);
    app.selection_anchor = Some(ClipId::from("b"));
    assert!(app.paste_clip_attributes());
    assert_eq!(app.engine.undo_depth(), 1);
    assert_eq!(app.engine.undo_label(), Some("Paste attributes"));
    let snapshot = app.snapshot();
    let track = &snapshot.project().timeline.tracks[0];
    let source = &track.clips[0];
    for target in &track.clips[1..] {
        assert_eq!(target.transform.position, source.transform.position);
        assert_eq!(target.transform.opacity, source.transform.opacity);
        assert_eq!(target.crop, source.crop);
        assert_eq!(
            target.layer_params.corner_radius,
            source.layer_params.corner_radius
        );
        assert_eq!(
            (target.video_fade_in_us, target.video_fade_out_us),
            (200_000, 350_000)
        );
        // Text/visual targets do not receive audio attributes; their defaults stay intact.
        assert_eq!(target.audio.volume, Animated::Static(1.0));
        assert_eq!(target.audio.pan, 0.0);
        assert_eq!((target.audio.fade_in_us, target.audio.fade_out_us), (0, 0));
        assert_eq!(target.audio.channel_mode, AudioChannelMode::Stereo);
        assert_eq!(target.effects.len(), 1);
        assert_eq!(target.effects[0].kind, source.effects[0].kind);
        assert_ne!(target.effects[0].id, source.effects[0].id);
    }
    assert_ne!(track.clips[1].effects[0].id, track.clips[2].effects[0].id);
    app.undo()?;
    let snapshot = app.snapshot();
    let track = &snapshot.project().timeline.tracks[0];
    assert_eq!(track.clips[1].transform.opacity, Animated::Static(1.0));
    assert!(track.clips[1].effects.is_empty());
    Ok(())
}

#[test]
fn fade_handles_edit_video_and_audio_fades_without_touching_opacity_keyframes()
-> Result<(), Box<dyn std::error::Error>> {
    use kerframe_core::{Animated, Keyframe};
    // Video fade on a visual clip keeps the opacity keyframes intact.
    let mut project = project_with_clips(Rational::new(30, 1), &[("a", 1_000_000, 2_000_000)]);
    {
        let track = Arc::make_mut(&mut project.timeline.tracks[0]);
        let clip = Arc::make_mut(&mut track.clips[0]);
        clip.transform.opacity = Animated::Keyframed(vec![
            Keyframe::new(0, 1.0, Default::default()),
            Keyframe::new(1_000_000, 0.5, Default::default()),
        ]);
    }
    let mut app = test_app_with_project(project)?;
    let cache = canvas::Cache::new();
    let bounds = widget_bounds();
    let viewport = app.timeline_view().viewport(bounds.width);
    let program = timeline_program(&app, &cache);
    let mut state = TimelineState::default();
    let start = Point::new(bounds.x + viewport.time_to_x(1_000_000), bounds.y + 28.0);
    seed_timeline_geometry(&program, &mut state, bounds, start);
    let (message, status) =
        timeline_press(&program, &mut state, bounds, start).ok_or("fade press")?;
    assert_eq!(message, None);
    assert_eq!(status, iced::event::Status::Captured);
    assert_eq!(
        app.active_interactive_edit().map(|edit| edit.kind),
        Some(InteractiveEditKind::FadeDrag)
    );
    let end = Point::new(
        bounds.x + viewport.time_to_x(1_500_000) + 0.0,
        bounds.y + 28.0,
    );
    let (message, _) =
        timeline_mouse_update(&program, &mut state, &move_drag_event(end), bounds, end)
            .ok_or("fade move")?;
    assert_eq!(message, None);
    let _ = timeline_redraw(&program, &mut state, bounds, end);
    let preview = app
        .preview_override()
        .ok_or("video fade preview override")?;
    assert_eq!(
        preview.video_fade,
        Some((kerframe_core::TrimEdge::Start, 500_000))
    );
    let snapshot = app.snapshot();
    assert_eq!(
        snapshot.project().timeline.tracks[0].clips[0].video_fade_in_us,
        0,
        "live preview must not mutate the project"
    );
    let (message, _) = timeline_mouse_update(
        &program,
        &mut state,
        &canvas::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
        bounds,
        end,
    )
    .ok_or("fade release")?;
    assert!(
        app.preview_override().is_none(),
        "MouseUp clears live preview"
    );
    let Some(Message::Edit(_, _, command)) = message else {
        panic!("expected fade edit, got {message:?}");
    };
    assert!(matches!(
        command.as_ref(),
        EditCommand::SetProperty {
            change: PropertyChange::VideoFade {
                duration_us: 500_000,
                ..
            }
        }
    ));
    // Message::Edit applies the single transaction on MouseUp.
    let _ = app.update(Message::Edit(
        app.snapshot().identity(),
        app.snapshot().revision(),
        command,
    ));
    assert_eq!(app.engine.undo_depth(), 1);
    let snapshot = app.snapshot();
    let clip = &snapshot.project().timeline.tracks[0].clips[0];
    assert_eq!(clip.video_fade_in_us, 500_000);
    assert_eq!(
        clip.transform.opacity,
        Animated::Keyframed(vec![
            Keyframe::new(0, 1.0, Default::default()),
            Keyframe::new(1_000_000, 0.5, Default::default()),
        ])
    );

    // Audio fade handle edits AudioParams.fade_* on an Audio track.
    use kerframe_core::{Asset, AssetId, AssetKind, AssetMetadata, AudioStreamInfo};
    let asset_id = AssetId::from("sound");
    let mut audio_project = Project::new(CanvasSettings {
        width: 64,
        height: 36,
        fps: Rational::new(30, 1),
        ..CanvasSettings::default()
    });
    audio_project.assets.insert(
        asset_id.clone(),
        Arc::new(Asset::new(
            asset_id.clone(),
            AssetKind::Audio,
            "sound.wav",
            "",
            AssetMetadata {
                duration_us: 4_000_000,
                audio_streams: vec![AudioStreamInfo {
                    stream_index: 0,
                    codec: "pcm".into(),
                    sample_rate: 48_000,
                    channels: 2,
                    language: None,
                }],
                ..AssetMetadata::default()
            },
        )),
    );
    let mut audio_track = Track::new(TrackId::from("audio"), TrackKind::Audio, "Audio");
    audio_track.push_clip(Clip::new_media(
        ClipId::from("sound-clip"),
        asset_id,
        1_000_000,
        0,
        2_000_000,
    ));
    audio_project.push_track(audio_track);
    let mut audio_app = test_app_with_project(audio_project)?;
    let program = timeline_program(&audio_app, &cache);
    let mut state = TimelineState::default();
    let start = Point::new(bounds.x + viewport.time_to_x(1_000_000), bounds.y + 28.0);
    seed_timeline_geometry(&program, &mut state, bounds, start);
    let _ = timeline_press(&program, &mut state, bounds, start).ok_or("audio fade press")?;
    assert_eq!(
        audio_app.active_interactive_edit().map(|edit| edit.kind),
        Some(InteractiveEditKind::FadeDrag)
    );
    let end = Point::new(bounds.x + viewport.time_to_x(1_500_000), bounds.y + 28.0);
    let _ = timeline_mouse_update(&program, &mut state, &move_drag_event(end), bounds, end)
        .ok_or("audio fade move")?;
    let _ = timeline_redraw(&program, &mut state, bounds, end);
    let (message, _) = timeline_mouse_update(
        &program,
        &mut state,
        &canvas::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
        bounds,
        end,
    )
    .ok_or("audio fade release")?;
    let Some(Message::Edit(_, _, command)) = message else {
        panic!("expected audio fade edit, got {message:?}");
    };
    let _ = audio_app.update(Message::Edit(
        audio_app.snapshot().identity(),
        audio_app.snapshot().revision(),
        command,
    ));
    assert_eq!(audio_app.engine.undo_depth(), 1);
    let snapshot = audio_app.snapshot();
    let clip = &snapshot.project().timeline.tracks[0].clips[0];
    assert_eq!(clip.audio.fade_in_us, 500_000);
    assert_eq!(clip.audio.fade_out_us, 0);
    Ok(())
}

#[test]
fn ripple_delete_gap_menu_and_revision_stay_inside_engine_transaction()
-> Result<(), Box<dyn std::error::Error>> {
    let project = project_with_clips(
        Rational::new(30, 1),
        &[("a", 0, 1_000_000), ("b", 3_000_000, 1_000_000)],
    );
    let mut app = test_app_with_project(project)?;
    let cache = canvas::Cache::new();
    let bounds = widget_bounds();
    let viewport = app.timeline_view().viewport(bounds.width);
    let program = timeline_program(&app, &cache);
    let mut state = TimelineState::default();
    let empty = Point::new(bounds.x + viewport.time_to_x(2_000_000), bounds.y + 50.0);
    seed_timeline_geometry(&program, &mut state, bounds, empty);
    let (message, status) = timeline_mouse_update(
        &program,
        &mut state,
        &canvas::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Right)),
        bounds,
        empty,
    )
    .ok_or("right press")?;
    assert_eq!(status, iced::event::Status::Captured);
    let Some(Message::GapMenu(_, Some(track), time)) = message else {
        panic!("expected gap menu, got {message:?}");
    };
    assert_eq!(track, TrackId::from("t1"));
    assert_eq!(time, 2_000_000);
    let _ = app.update(Message::GapMenu(empty, Some(track.clone()), time));
    assert!(app.gap_menu.is_some());
    let _ = app.update(Message::Edit(
        app.snapshot().identity(),
        app.snapshot().revision(),
        Box::new(EditCommand::RippleDeleteGap {
            track_id: track,
            start_us: time,
            ripple_scope: kerframe_core::RippleScope::AllUnlockedTracks,
        }),
    ));
    assert!(app.gap_menu.is_none());
    assert_eq!(app.engine.undo_depth(), 1);
    let snapshot = app.snapshot();
    let track = &snapshot.project().timeline.tracks[0];
    assert_eq!(track.clips[0].timeline_start, 0);
    assert_eq!(track.clips[1].timeline_start, 1_000_000);
    app.undo()?;
    let snapshot = app.snapshot();
    let track = &snapshot.project().timeline.tracks[0];
    assert_eq!(track.clips[1].timeline_start, 3_000_000);
    Ok(())
}

#[test]
fn mixed_track_rows_hit_the_original_model_indices() -> Result<(), Box<dyn std::error::Error>> {
    let mut project = Project::new(CanvasSettings::default());
    for (id, kind) in [
        ("v1", TrackKind::Video),
        ("a1", TrackKind::Audio),
        ("v2", TrackKind::Video),
        ("a2", TrackKind::Audio),
        ("t1", TrackKind::OverlayText),
    ] {
        project.push_track(Track::new(TrackId::from(id), kind, id));
    }
    let mut app = test_app_with_project(project)?;
    assert!(app.set_track_height(TrackId::from("v2"), 84.0));
    let viewport = app.timeline_viewport(800.0);
    let geometry = crate::timeline::TrackLayout::new(&viewport, 1.0);
    let mut y = geometry.ruler_height;
    for index in [4, 2, 0, 1, 3] {
        assert_eq!(geometry.track_top(index), y);
        y += geometry.track_height_at(index);
        assert_eq!(geometry.track_index_at_y(y - 1.0), index);
    }
    Ok(())
}

#[test]
fn live_audio_preview_drag_writes_override_without_history_or_project_revision()
-> Result<(), Box<dyn std::error::Error>> {
    let mut app = test_app_with_project(audio_move_project())?;
    let revision = app.snapshot().revision();
    let undo_depth = app.engine.undo_depth();
    let history_len = app.engine.history_entries().len();
    let track = TrackId::from("audio");
    let clip = ClipId::from("sound-clip");

    app.transport.preview_track_gain(&track, -6.0);
    app.transport.preview_clip_volume(&clip, 0.5);
    let live = app.transport.live_audio_override();
    assert_eq!(live.track_gain_db(&track, revision), Some(-6.0));
    assert_eq!(live.clip_volume(&clip, revision), Some(0.5));
    assert_eq!(app.snapshot().revision(), revision);
    assert_eq!(app.engine.undo_depth(), undo_depth);
    assert_eq!(app.engine.history_entries().len(), history_len);

    app.transport.clear_track_gain_preview();
    app.transport.clear_clip_volume_preview(&clip);
    let live = app.transport.live_audio_override();
    assert_eq!(live.track_gain_db(&track, revision), None);
    assert_eq!(live.clip_volume(&clip, revision), None);

    // MouseUp commits exactly one transaction / one history step.
    let _ = app.update(Message::CommitTrackGain {
        track_id: track,
        gain_db: -6.0,
    });
    assert_eq!(app.snapshot().revision(), revision + 1);
    assert_eq!(app.engine.undo_depth(), undo_depth + 1);
    assert_eq!(app.engine.history_entries().len(), history_len + 1);
    Ok(())
}

#[test]
fn splitter_commit_uses_the_same_viewport_clamp_as_drag_limits()
-> Result<(), Box<dyn std::error::Error>> {
    let mut app = test_app_with_project(Project::new(CanvasSettings::default()))?;
    let _ = app.update(Message::WindowResized(iced::Size::new(1280.0, 900.0)));
    let scale = app.tokens.ui_scale.max(0.01);
    let (_, _, expected_max) = crate::clamp_layout_values(
        1280.0 / scale,
        900.0 / scale,
        app.ui_layout().left_width_px,
        app.ui_layout().inspector_width_px,
        1_000_000.0,
    );
    let _ = app.update(Message::SplitterCommitted(
        SplitterKind::TimelineHeight,
        10_000.0,
    ));
    assert_eq!(app.ui_layout().timeline_height_px, expected_max);
    let (_, _, after) = crate::clamp_layout_values(
        1280.0 / scale,
        900.0 / scale,
        app.ui_layout().left_width_px,
        app.ui_layout().inspector_width_px,
        10_000.0,
    );
    assert_eq!(app.ui_layout().timeline_height_px, after);
    Ok(())
}

#[test]
fn action_close_dismisses_welcome_settings_and_top_menu() -> Result<(), Box<dyn std::error::Error>>
{
    let mut app = test_app_with_project(Project::new(CanvasSettings::default()))?;
    assert!(app.show_welcome);
    let _ = app.update(Message::Action(Action::Close));
    assert!(!app.show_welcome);
    let _ = app.update(Message::OpenProjectSettings);
    assert!(app.project_settings.is_some());
    let _ = app.update(Message::Action(Action::Close));
    assert!(app.project_settings.is_none());
    let _ = app.update(Message::TopMenu(TopMenu::File));
    assert!(app.active_menu.is_some());
    let _ = app.update(Message::Action(Action::Close));
    assert!(app.active_menu.is_none());
    Ok(())
}

#[test]
fn visual_tracks_follow_strict_z_order_and_new_text_tracks_append_on_top()
-> Result<(), Box<dyn std::error::Error>> {
    let mut project = Project::new(CanvasSettings::default());
    project.push_track(Track::new(TrackId::from("v1"), TrackKind::Video, "V1"));
    project.push_track(Track::new(TrackId::from("a1"), TrackKind::Audio, "A1"));
    project.push_track(Track::new(
        TrackId::from("t1"),
        TrackKind::OverlayText,
        "T1",
    ));
    project.push_track(Track::new(TrackId::from("v2"), TrackKind::Video, "V2"));
    assert_eq!(crate::timeline::display_order(&project), vec![3, 2, 0, 1]);
    let mut app = test_app_with_project(project)?;
    let _ = app.update(Message::AddTrack(TrackKind::OverlayText));
    let snapshot = app.snapshot();
    let order = crate::timeline::display_order(snapshot.project());
    assert_eq!(order.first().copied(), Some(4));
    let tracks = &snapshot.project().timeline.tracks;
    let audio_row = order
        .iter()
        .position(|&index| tracks[index].kind == TrackKind::Audio)
        .ok_or("audio track")?;
    assert!(
        order[audio_row..]
            .iter()
            .all(|&index| tracks[index].kind == TrackKind::Audio),
        "all audio rows stay grouped below visual tracks"
    );
    Ok(())
}

#[test]
fn toast_pause_and_fps_presets_preserve_project() -> Result<(), Box<dyn std::error::Error>> {
    let mut app = test_app_with_project(Project::new(CanvasSettings::default()))?;
    let revision = app.snapshot.revision();
    app.notify("Saved".into(), Some("frame.png".into()));
    let _ = app.update(Message::ToastHover(true));
    let _ = app.update(Message::ToastTick);
    assert_eq!(app.toast_ticks, 45);
    let _ = app.update(Message::ToastHover(false));
    for _ in 0..45 {
        let _ = app.update(Message::ToastTick);
    }
    assert!(app.status_notice.is_none() && app.toast_path.is_none());
    app.open_project_settings();
    let _ = app.update(Message::Fps("29.97"));
    let draft = app.project_settings.as_ref().ok_or("draft")?;
    assert_eq!(
        (draft.fps_num.as_str(), draft.fps_den.as_str()),
        ("30000", "1001")
    );
    let _ = app.update(Message::CancelProjectSettings);
    assert_eq!(app.snapshot.revision(), revision);
    Ok(())
}
#[test]
fn track_height_resize_is_session_only_and_clamped() -> Result<(), Box<dyn std::error::Error>> {
    let mut project = project_with_clips(Rational::new(30, 1), &[("a", 0, 1_000_000)]);
    push_text_track(&mut project, "t2", &[("b", 1_500_000, 1_000_000)]);
    let mut app = test_app_with_project(project)?;
    let revision = app.snapshot().revision();
    assert_eq!(
        app.track_height(&TrackId::from("t1")),
        crate::timeline::DEFAULT_TRACK_HEIGHT
    );
    *app.timeline_key.borrow_mut() = Some(TimelineKey {
        identity: app.snapshot().identity(),
        revision,
        view: app.timeline_view(),
        theme_generation: app.theme_generation,
    });
    assert!(app.set_track_height(TrackId::from("t1"), 84.0));
    assert!(
        app.timeline_key.borrow().is_none(),
        "track height changes must invalidate the cached timeline view key"
    );
    assert_eq!(app.track_height(&TrackId::from("t1")), 84.0);
    assert_eq!(app.track_height(&TrackId::from("t2")), 56.0);
    assert_eq!(app.snapshot().revision(), revision);
    assert_eq!(app.engine.undo_depth(), 0);
    assert!(!app.can_undo());
    // Higher visual layers appear above the resized base layer.
    let viewport = app.timeline_viewport(800.0);
    let geometry = crate::timeline::TrackLayout::new(&viewport, 1.0);
    assert_eq!(geometry.track_height_at(0), 84.0);
    assert_eq!(geometry.track_top(0), geometry.ruler_height + 56.0);
    assert_eq!(geometry.track_index_at_y(geometry.ruler_height + 70.0), 0);
    assert_eq!(geometry.track_index_at_y(geometry.ruler_height + 20.0), 1);
    // Clamps to usable bounds and ignores non-finite values.
    assert!(app.set_track_height(TrackId::from("t1"), 5000.0));
    assert_eq!(app.track_height(&TrackId::from("t1")), 180.0);
    assert!(!app.set_track_height(TrackId::from("t1"), f32::NAN));
    // An edit keeps the session height without touching Undo metadata/selection.
    app.selected_clips = BTreeSet::from([ClipId::from("a")]);
    app.action(Action::Toggle);
    assert_eq!(app.track_height(&TrackId::from("t1")), 180.0);
    assert_eq!(app.engine.undo_depth(), 1);
    // Reload resets session heights and clears undo.
    app.load_project(project_with_clips(
        Rational::new(30, 1),
        &[("fresh", 0, 1_000_000)],
    ))?;
    assert_eq!(
        app.track_height(&TrackId::from("fresh")),
        crate::timeline::DEFAULT_TRACK_HEIGHT
    );
    assert_eq!(app.engine.undo_depth(), 0);
    Ok(())
}

#[test]
fn ui_property_series_coalesce_while_gestures_and_discrete_toggles_stay_separate()
-> Result<(), Box<dyn std::error::Error>> {
    let project = project_with_clips(Rational::new(30, 1), &[("a", 1_000_000, 2_000_000)]);
    let mut app = test_app_with_project(project)?;
    for value in [0.9, 0.8, 0.7] {
        let _ = app.update(Message::Property(Box::new(PropertyChange::Opacity {
            clip_id: ClipId::from("a"),
            value,
        })));
    }
    assert_eq!(app.engine.undo_depth(), 1);
    assert_eq!(app.snapshot().revision(), 3);
    assert_eq!(
        app.snapshot()
            .project()
            .find_clip(&ClipId::from("a"))
            .ok_or("clip")?
            .2
            .transform
            .opacity,
        kerframe_core::Animated::Static(0.7)
    );
    // A pointer-style edit breaks the active keyboard series even for the same property.
    let identity = app.snapshot().identity();
    let revision = app.snapshot().revision();
    let _ = app.update(Message::Edit(
        identity,
        revision,
        Box::new(EditCommand::SetProperty {
            change: PropertyChange::Opacity {
                clip_id: ClipId::from("a"),
                value: 0.65,
            },
        }),
    ));
    assert_eq!(app.engine.undo_depth(), 2);
    // A different property starts a new history step.
    let _ = app.update(Message::Property(Box::new(
        PropertyChange::TransformScale {
            clip_id: ClipId::from("a"),
            value: 1.25,
        },
    )));
    assert_eq!(app.engine.undo_depth(), 3);
    // Independent pointer gestures never merge into each other.
    let identity = app.snapshot().identity();
    let revision = app.snapshot().revision();
    let _ = app.update(Message::Edit(
        identity,
        revision,
        Box::new(EditCommand::SetProperty {
            change: PropertyChange::Opacity {
                clip_id: ClipId::from("a"),
                value: 0.55,
            },
        }),
    ));
    assert_eq!(app.engine.undo_depth(), 4);
    // Discrete keyboard toggle actions stay individual undo steps.
    app.selected_clips = BTreeSet::from([ClipId::from("a")]);
    for _ in 0..2 {
        app.action(Action::Toggle);
    }
    assert_eq!(app.engine.undo_depth(), 6);
    app.undo()?;
    assert_eq!(app.engine.undo_depth(), 5);
    Ok(())
}
#[test]
fn context_menus_offer_copy_paste_attributes_and_ripple_delete_gap()
-> Result<(), Box<dyn std::error::Error>> {
    use iced::advanced::layout;
    use iced::advanced::widget::Tree;
    ensure_test_fonts();
    let renderer = test_renderer()?;
    let size = iced::Size::new(1100.0, 760.0);
    let project = project_with_clips(
        Rational::new(30, 1),
        &[("a", 0, 1_000_000), ("b", 3_000_000, 1_000_000)],
    );
    let mut app = test_app_with_project(project)?;
    let _ = app.update(Message::Menu(
        Point::new(60.0, 120.0),
        Some(ClipId::from("a")),
        None,
        0,
    ));
    let labels = |app: &App| -> Vec<String> {
        let mut element = app.view();
        let mut tree = Tree::new(&element);
        let node = element.as_widget_mut().layout(
            &mut tree,
            &renderer,
            &layout::Limits::new(iced::Size::ZERO, size),
        );
        let mut probe = TextProbe::default();
        element.as_widget_mut().operate(
            &mut tree,
            layout::Layout::new(&node),
            &renderer,
            &mut probe,
        );
        probe.texts.into_iter().map(|(text, _)| text).collect()
    };
    let clip_labels = labels(&app);
    for expected in ["Copy Attributes", "Paste Attributes"] {
        assert!(
            clip_labels.iter().any(|text| text == expected),
            "clip menu must contain {expected}: {clip_labels:?}"
        );
    }
    let _ = app.update(Message::Action(Action::Close));
    let _ = app.update(Message::GapMenu(
        Point::new(60.0, 120.0),
        Some(TrackId::from("t1")),
        2_000_000,
    ));
    let gap_labels = labels(&app);
    for expected in ["Ripple Delete Gap", "Ripple Delete Gap (Track Only)"] {
        assert!(
            gap_labels.iter().any(|text| text == expected),
            "empty timeline menu must contain {expected}: {gap_labels:?}"
        );
    }
    let _ = app.update(Message::Action(Action::Close));
    assert!(app.gap_menu.is_none());
    Ok(())
}
#[test]
fn gesture_transactions_are_isolated_from_adjacent_same_key_property_series()
-> Result<(), Box<dyn std::error::Error>> {
    use kerframe_core::Animated;
    let project = project_with_clips(Rational::new(30, 1), &[("a", 1_000_000, 2_000_000)]);
    let mut app = test_app_with_project(project)?;
    let gesture = |app: &mut App, value: f32| {
        let _ = app.update(Message::Edit(
            app.snapshot().identity(),
            app.snapshot().revision(),
            Box::new(EditCommand::SetProperty {
                change: PropertyChange::Opacity {
                    clip_id: ClipId::from("a"),
                    value,
                },
            }),
        ));
    };
    let property = |app: &mut App, value: f32| {
        let _ = app.update(Message::Property(Box::new(PropertyChange::Opacity {
            clip_id: ClipId::from("a"),
            value,
        })));
    };
    let opacity = |app: &App| {
        app.snapshot()
            .project()
            .find_clip(&ClipId::from("a"))
            .map(|(_, _, clip)| clip.transform.opacity.clone())
    };
    // Gesture followed by a same-key property edit: not merged; one undo returns to the
    // gesture result, not to the pre-gesture state.
    gesture(&mut app, 0.8);
    property(&mut app, 0.6);
    assert_eq!(app.engine.undo_depth(), 2);
    app.undo()?;
    assert_eq!(opacity(&app), Some(Animated::Static(0.8)));
    app.undo()?;
    assert_eq!(opacity(&app), Some(Animated::Static(1.0)));
    // Property series followed by a same-key gesture: the gesture breaks the series first.
    property(&mut app, 0.7);
    gesture(&mut app, 0.5);
    assert_eq!(app.engine.undo_depth(), 2);
    app.undo()?;
    assert_eq!(opacity(&app), Some(Animated::Static(0.7)));
    app.undo()?;
    assert_eq!(opacity(&app), Some(Animated::Static(1.0)));

    // Fader gesture commits (CommitTrackGain) are isolated the same way.
    let mut app = test_app_with_project(audio_move_project())?;
    let track_gain = |app: &App| {
        app.snapshot()
            .project()
            .find_track(&TrackId::from("audio"))
            .map(|(_, track)| track.gain_db)
    };
    let _ = app.update(Message::CommitTrackGain {
        track_id: TrackId::from("audio"),
        gain_db: -6.0,
    });
    let _ = app.update(Message::Property(Box::new(PropertyChange::TrackGain {
        track_id: TrackId::from("audio"),
        gain_db: -3.0,
    })));
    assert_eq!(app.engine.undo_depth(), 2);
    app.undo()?;
    assert_eq!(track_gain(&app), Some(-6.0));
    app.undo()?;
    assert_eq!(track_gain(&app), Some(0.0));
    let _ = app.update(Message::Property(Box::new(PropertyChange::TrackGain {
        track_id: TrackId::from("audio"),
        gain_db: -9.0,
    })));
    let _ = app.update(Message::CommitTrackGain {
        track_id: TrackId::from("audio"),
        gain_db: -4.0,
    });
    assert_eq!(app.engine.undo_depth(), 2);
    app.undo()?;
    assert_eq!(track_gain(&app), Some(-9.0));
    app.undo()?;
    assert_eq!(track_gain(&app), Some(0.0));
    Ok(())
}
