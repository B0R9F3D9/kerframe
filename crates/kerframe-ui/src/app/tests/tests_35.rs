//! Task 3.5 UI coverage: linked A/V selection/move/razor/trim, ripple delete/trim and J/L-cut.

use super::*;
use kerframe_core::{ClipId, EditCommand, LinkGroupId, RippleScope, TrimEdge};

fn linked_two_track_project() -> Project {
    let mut project = Project::new(CanvasSettings {
        fps: Rational::new(30, 1),
        ..CanvasSettings::default()
    });
    push_text_track(&mut project, "t1", &[("video", 1_000_000, 2_000_000)]);
    push_text_track(
        &mut project,
        "t2",
        &[
            ("audio", 1_000_000, 2_000_000),
            ("next", 4_000_000, 1_000_000),
        ],
    );
    for track in &mut project.timeline.tracks {
        let track = Arc::make_mut(track);
        for slot in &mut track.clips {
            if slot.id == ClipId::from("video") || slot.id == ClipId::from("audio") {
                Arc::make_mut(slot).link_group = Some(LinkGroupId::from("av"));
            }
        }
    }
    project
}

fn ripple_pair_project() -> Project {
    let mut project = Project::new(CanvasSettings {
        fps: Rational::new(30, 1),
        ..CanvasSettings::default()
    });
    push_text_track(
        &mut project,
        "v1",
        &[("v1", 0, 2_000_000), ("v2", 2_000_000, 2_000_000)],
    );
    push_text_track(
        &mut project,
        "a1",
        &[("a1", 0, 2_000_000), ("a2", 2_000_000, 2_000_000)],
    );
    push_text_track(&mut project, "t1", &[("sub", 2_000_000, 2_000_000)]);
    for track in &mut project.timeline.tracks {
        let track = Arc::make_mut(track);
        for slot in &mut track.clips {
            if slot.id == ClipId::from("v1") || slot.id == ClipId::from("a1") {
                Arc::make_mut(slot).link_group = Some(LinkGroupId::from("av"));
            }
        }
    }
    project
}

fn trim_collision_project() -> Project {
    let mut project = Project::new(CanvasSettings {
        fps: Rational::new(30, 1),
        ..CanvasSettings::default()
    });
    push_text_track(
        &mut project,
        "t1",
        &[("a", 0, 2_000_000), ("b", 2_000_000, 1_000_000)],
    );
    push_text_track(
        &mut project,
        "t2",
        &[("c", 0, 1_500_000), ("d", 2_000_000, 1_000_000)],
    );
    project
}

fn clip_starts(app: &App, track_id: &str) -> Vec<TimeUs> {
    let snapshot = app.snapshot();
    snapshot
        .project()
        .timeline
        .tracks
        .iter()
        .find(|track| track.id == TrackId::from(track_id))
        .map(|track| track.clips.iter().map(|clip| clip.timeline_start).collect())
        .unwrap_or_default()
}

fn clip_duration(app: &App, clip_id: &str) -> TimeUs {
    let snapshot = app.snapshot();
    snapshot
        .project()
        .find_clip(&ClipId::from(clip_id))
        .unwrap()
        .2
        .duration
}

fn track_mid_y(app: &App, bounds: Rectangle, track_index: usize) -> f32 {
    let geometry = crate::timeline::TrackLayout::new(&app.timeline_viewport(bounds.width), 1.);
    let (top, bottom) = geometry.clip_vertical_range(track_index);
    bounds.y + (top + bottom) * 0.5
}

fn drive_drag(
    app: &mut App,
    cache: &canvas::Cache,
    bounds: Rectangle,
    modifiers: Option<iced::keyboard::Modifiers>,
    press: Point,
    end: Point,
) -> Result<Option<Message>, Box<dyn std::error::Error>> {
    let program = timeline_program(app, cache);
    let mut state = TimelineState::default();
    seed_timeline_geometry(&program, &mut state, bounds, press);
    if let Some(modifiers) = modifiers {
        let _ = timeline_mouse_update(
            &program,
            &mut state,
            &canvas::Event::Keyboard(iced::keyboard::Event::ModifiersChanged(modifiers)),
            bounds,
            press,
        );
    }
    let (message, status) = timeline_press(&program, &mut state, bounds, press).ok_or("press")?;
    assert_eq!(message, None, "press must not publish a message");
    assert_eq!(status, iced::event::Status::Captured);
    let (message, status) =
        timeline_mouse_update(&program, &mut state, &move_drag_event(end), bounds, end)
            .ok_or("motion")?;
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
    .ok_or("release")?;
    drop(program);
    if let Some(message) = message {
        let _ = app.update(message.clone());
        Ok(Some(message))
    } else {
        Ok(None)
    }
}

fn click_at(
    app: &mut App,
    cache: &canvas::Cache,
    bounds: Rectangle,
    modifiers: Option<iced::keyboard::Modifiers>,
    point: Point,
) -> Result<Option<Message>, Box<dyn std::error::Error>> {
    let program = timeline_program(app, cache);
    let mut state = TimelineState::default();
    seed_timeline_geometry(&program, &mut state, bounds, point);
    if let Some(modifiers) = modifiers {
        let _ = timeline_mouse_update(
            &program,
            &mut state,
            &canvas::Event::Keyboard(iced::keyboard::Event::ModifiersChanged(modifiers)),
            bounds,
            point,
        );
    }
    let (message, _) = timeline_press(&program, &mut state, bounds, point).ok_or("press")?;
    if let Some(message) = message {
        drop(program);
        let _ = app.update(message.clone());
        return Ok(Some(message));
    }
    let (message, _) = timeline_mouse_update(
        &program,
        &mut state,
        &canvas::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
        bounds,
        point,
    )
    .ok_or("release")?;
    drop(program);
    if let Some(message) = message {
        let _ = app.update(message.clone());
        Ok(Some(message))
    } else {
        Ok(None)
    }
}

#[test]
fn link_unlink_and_shortcuts_toggle_groups() -> Result<(), Box<dyn std::error::Error>> {
    let mut project = Project::new(CanvasSettings::default());
    push_text_track(&mut project, "t1", &[("a", 0, 1_000_000)]);
    push_text_track(&mut project, "t2", &[("x", 0, 1_000_000)]);
    let mut app = test_app_with_project(project)?;
    app.selected_clips = BTreeSet::from([ClipId::from("a"), ClipId::from("x")]);
    app.action(Action::Link);
    assert!(app.action_error().is_none(), "{:?}", app.action_error());
    let snapshot = app.snapshot();
    let project = snapshot.project();
    let a = project.find_clip(&ClipId::from("a")).unwrap().2;
    let x = project.find_clip(&ClipId::from("x")).unwrap().2;
    assert!(a.link_group.is_some());
    assert_eq!(a.link_group, x.link_group);
    assert_eq!(app.engine.undo_depth(), 1);
    app.undo()?;
    let snapshot = app.snapshot();
    assert_eq!(
        snapshot
            .project()
            .find_clip(&ClipId::from("a"))
            .unwrap()
            .2
            .link_group,
        None
    );

    app.selected_clips = BTreeSet::from([ClipId::from("a"), ClipId::from("x")]);
    app.action(Action::ToggleLinkGroup);
    assert!(app.action_error().is_none(), "{:?}", app.action_error());
    let snapshot = app.snapshot();
    let project = snapshot.project();
    assert_eq!(
        project.find_clip(&ClipId::from("a")).unwrap().2.link_group,
        project.find_clip(&ClipId::from("x")).unwrap().2.link_group
    );
    app.action(Action::ToggleLinkGroup);
    let snapshot = app.snapshot();
    assert_eq!(
        snapshot
            .project()
            .find_clip(&ClipId::from("a"))
            .unwrap()
            .2
            .link_group,
        None
    );

    use iced::keyboard::key::{Code, Named, Physical};
    use iced::keyboard::{Event as KeyEvent, Key, Location, Modifiers};
    let shortcut = runtime::update::shortcut;
    let named = |key: Named, modifiers: Modifiers| {
        iced::Event::Keyboard(KeyEvent::KeyPressed {
            key: Key::Named(key),
            modified_key: Key::Named(key),
            physical_key: Physical::Code(Code::Delete),
            location: Location::Standard,
            modifiers,
            text: None,
            repeat: false,
        })
    };
    assert_eq!(
        shortcut(named(Named::Delete, Modifiers::SHIFT)),
        Some(Message::Action(Action::RippleDelete))
    );
    assert_eq!(
        shortcut(named(Named::Backspace, Modifiers::SHIFT)),
        Some(Message::Action(Action::RippleDelete))
    );
    let key_l = iced::Event::Keyboard(KeyEvent::KeyPressed {
        key: Key::Character("l".into()),
        modified_key: Key::Character("l".into()),
        physical_key: Physical::Code(Code::KeyL),
        location: Location::Standard,
        modifiers: Modifiers::CTRL,
        text: None,
        repeat: false,
    });
    assert_eq!(
        shortcut(key_l),
        Some(Message::Action(Action::ToggleLinkGroup))
    );
    Ok(())
}

#[test]
fn click_selects_linked_group_and_plain_drag_moves_it_together()
-> Result<(), Box<dyn std::error::Error>> {
    let mut app = test_app_with_project(linked_two_track_project())?;
    app.set_timeline_tool(TimelineTool::Move);
    let cache = canvas::Cache::new();
    let bounds = widget_bounds();
    let viewport = app.timeline_view().viewport(bounds.width);
    let video_point = Point::new(
        bounds.x + viewport.time_to_x(2_000_000),
        track_mid_y(&app, bounds, 0),
    );
    let message = click_at(&mut app, &cache, bounds, None, video_point)?.ok_or("click select")?;
    assert_eq!(message, Message::Select(Some(ClipId::from("video"))));
    assert_eq!(
        app.selected_clips,
        BTreeSet::from([ClipId::from("video"), ClipId::from("audio")]),
        "clicking a linked clip selects the whole unlocked group"
    );

    let end = Point::new(bounds.x + viewport.time_to_x(2_500_000), video_point.y);
    let message = drive_drag(&mut app, &cache, bounds, None, video_point, end)?
        .ok_or("linked move commit")?;
    assert!(
        matches!(message, Message::MoveClips(_, _, ref commands) if commands.len() == 2),
        "linked drag must move video and audio in one transaction: {message:?}"
    );
    assert!(app.action_error().is_none(), "{:?}", app.action_error());
    assert_eq!(clip_starts(&app, "t1"), vec![1_500_000]);
    assert_eq!(clip_starts(&app, "t2"), vec![1_500_000, 4_000_000]);
    assert_eq!(app.engine.undo_depth(), 1);
    app.undo()?;
    assert_eq!(clip_starts(&app, "t1"), vec![1_000_000]);
    assert_eq!(clip_starts(&app, "t2"), vec![1_000_000, 4_000_000]);
    Ok(())
}

#[test]
fn ctrl_click_deselects_and_ctrl_drag_moves_only_linked_audio()
-> Result<(), Box<dyn std::error::Error>> {
    use iced::keyboard::Modifiers;
    let mut app = test_app_with_project(linked_two_track_project())?;
    app.set_timeline_tool(TimelineTool::Move);
    let _ = app.update(Message::Select(Some(ClipId::from("video"))));
    assert_eq!(
        app.selected_clips,
        BTreeSet::from([ClipId::from("video"), ClipId::from("audio")])
    );
    let cache = canvas::Cache::new();
    let bounds = widget_bounds();
    let viewport = app.timeline_view().viewport(bounds.width);
    let video_point = Point::new(
        bounds.x + viewport.time_to_x(2_000_000),
        track_mid_y(&app, bounds, 0),
    );
    // Ctrl+click on an already selected clip deselects it on release without dragging.
    let message = click_at(&mut app, &cache, bounds, Some(Modifiers::CTRL), video_point)?
        .ok_or("ctrl click toggle")?;
    assert_eq!(message, Message::SelectToggle(ClipId::from("video")));
    assert!(!app.selected_clips.contains(&ClipId::from("video")));
    assert!(app.selected_clips.contains(&ClipId::from("audio")));

    // Select the linked group again, then Ctrl+drag only the audio clip.
    let _ = app.update(Message::Select(Some(ClipId::from("video"))));
    let audio_point = Point::new(
        bounds.x + viewport.time_to_x(2_000_000),
        track_mid_y(&app, bounds, 1),
    );
    let end = Point::new(bounds.x + viewport.time_to_x(2_500_000), audio_point.y);
    let message = drive_drag(
        &mut app,
        &cache,
        bounds,
        Some(Modifiers::CTRL),
        audio_point,
        end,
    )?
    .ok_or("ctrl audio move commit")?;
    assert!(
        matches!(message, Message::MoveClip { .. }),
        "Ctrl+drag must emit a single MoveClip, got {message:?}"
    );
    assert!(app.action_error().is_none(), "{:?}", app.action_error());
    assert_eq!(clip_starts(&app, "t1"), vec![1_000_000]);
    assert_eq!(clip_starts(&app, "t2"), vec![1_500_000, 4_000_000]);
    assert_eq!(app.engine.undo_depth(), 1);
    app.undo()?;
    assert_eq!(clip_starts(&app, "t2"), vec![1_000_000, 4_000_000]);
    Ok(())
}

#[test]
fn razor_splits_linked_pair_and_ctrl_razor_splits_only_one_clip()
-> Result<(), Box<dyn std::error::Error>> {
    use iced::keyboard::Modifiers;
    let mut app = test_app_with_project(linked_two_track_project())?;
    app.set_timeline_tool(TimelineTool::Razor);
    let cache = canvas::Cache::new();
    let bounds = widget_bounds();
    let viewport = app.timeline_view().viewport(bounds.width);
    let point = Point::new(
        bounds.x + viewport.time_to_x(2_000_000),
        track_mid_y(&app, bounds, 0),
    );
    let message = click_at(&mut app, &cache, bounds, None, point)?.ok_or("razor message")?;
    assert!(
        matches!(
            message,
            Message::SplitClip { ref clip_id, at_us: 2_000_000 } if clip_id == &ClipId::from("video")
        ),
        "unexpected razor message: {message:?}"
    );
    assert!(app.action_error().is_none(), "{:?}", app.action_error());
    let snapshot = app.snapshot();
    let project = snapshot.project();
    let v_right = project
        .timeline
        .tracks
        .iter()
        .flat_map(|track| &track.clips)
        .find(|clip| {
            clip.id != ClipId::from("video")
                && clip.id != ClipId::from("audio")
                && clip.id != ClipId::from("next")
                && clip.timeline_start == 2_000_000
        })
        .cloned()
        .ok_or("video right half")?;
    let a_right = project
        .timeline
        .tracks
        .iter()
        .flat_map(|track| &track.clips)
        .filter(|clip| clip.timeline_start == 2_000_000 && clip.id != ClipId::from("video"))
        .filter(|clip| clip.id != ClipId::from("audio") && clip.id != ClipId::from("next"))
        .find(|clip| clip.link_group.is_some())
        .cloned()
        .ok_or("audio right half")?;
    assert!(v_right.link_group.is_some());
    assert_eq!(v_right.link_group, a_right.link_group);
    assert_ne!(v_right.link_group, Some(LinkGroupId::from("av")));
    let left_video = project.find_clip(&ClipId::from("video")).unwrap().2;
    let left_audio = project.find_clip(&ClipId::from("audio")).unwrap().2;
    assert_eq!(left_video.link_group, Some(LinkGroupId::from("av")));
    assert_eq!(left_audio.link_group, Some(LinkGroupId::from("av")));
    assert_eq!(app.engine.undo_depth(), 1);
    app.undo()?;

    // Ctrl+Razor splits only the clicked clip.
    let message = click_at(&mut app, &cache, bounds, Some(Modifiers::CTRL), point)?
        .ok_or("ctrl razor message")?;
    assert!(
        matches!(message, Message::SplitClipSingle { .. }),
        "unexpected ctrl razor message: {message:?}"
    );
    assert!(app.action_error().is_none(), "{:?}", app.action_error());
    let snapshot = app.snapshot();
    let project = snapshot.project();
    let track0 = project
        .timeline
        .tracks
        .iter()
        .find(|track| track.id == TrackId::from("t1"))
        .unwrap();
    let track1 = project
        .timeline
        .tracks
        .iter()
        .find(|track| track.id == TrackId::from("t2"))
        .unwrap();
    assert_eq!(track0.clips.len(), 2);
    assert_eq!(track1.clips.len(), 2, "audio clip stays unsplit");
    let right = track0
        .clips
        .iter()
        .find(|clip| clip.timeline_start == 2_000_000)
        .unwrap();
    assert_eq!(right.link_group, None);
    assert_eq!(
        project
            .find_clip(&ClipId::from("video"))
            .unwrap()
            .2
            .link_group,
        Some(LinkGroupId::from("av"))
    );
    Ok(())
}

#[test]
fn trim_linked_pair_together_and_ctrl_trim_audio_is_jl_cut()
-> Result<(), Box<dyn std::error::Error>> {
    use iced::keyboard::Modifiers;
    let mut app = test_app_with_project(linked_two_track_project())?;
    app.set_timeline_tool(TimelineTool::Move);
    let cache = canvas::Cache::new();
    let bounds = widget_bounds();
    let viewport = app.timeline_view().viewport(bounds.width);
    let press = Point::new(
        bounds.x + viewport.time_to_x(3_000_000) - 2.0,
        track_mid_y(&app, bounds, 0),
    );
    let end = Point::new(bounds.x + viewport.time_to_x(2_500_000), press.y);
    let message =
        drive_drag(&mut app, &cache, bounds, None, press, end)?.ok_or("linked trim commit")?;
    assert!(
        matches!(message, Message::MoveClips(_, _, ref commands) if commands.len() == 2),
        "linked trim must commit both clips in one transaction: {message:?}"
    );
    assert!(app.action_error().is_none(), "{:?}", app.action_error());
    assert_eq!(clip_duration(&app, "video"), 1_500_000);
    assert_eq!(clip_duration(&app, "audio"), 1_500_000);
    assert_eq!(app.engine.undo_label(), Some("Trim clip"));
    assert_eq!(app.engine.undo_depth(), 1);
    app.undo()?;
    assert_eq!(clip_duration(&app, "video"), 2_000_000);
    assert_eq!(clip_duration(&app, "audio"), 2_000_000);

    // Ctrl+Trim on the linked audio clip edits only audio (J/L-cut).
    let audio_press = Point::new(
        bounds.x + viewport.time_to_x(3_000_000) - 2.0,
        track_mid_y(&app, bounds, 1),
    );
    let audio_end = Point::new(bounds.x + viewport.time_to_x(2_500_000), audio_press.y);
    let message = drive_drag(
        &mut app,
        &cache,
        bounds,
        Some(Modifiers::CTRL),
        audio_press,
        audio_end,
    )?
    .ok_or("ctrl audio trim commit")?;
    assert!(
        matches!(message, Message::Edit(_, _, ref command) if matches!(command.as_ref(), EditCommand::TrimClip { clip_id, .. } if clip_id == &ClipId::from("audio"))),
        "Ctrl+Trim must emit a single TrimClip for audio: {message:?}"
    );
    assert!(app.action_error().is_none(), "{:?}", app.action_error());
    assert_eq!(clip_duration(&app, "audio"), 1_500_000);
    assert_eq!(clip_duration(&app, "video"), 2_000_000);
    assert_eq!(app.engine.undo_depth(), 1);
    Ok(())
}

#[test]
fn ripple_delete_action_removes_linked_pair_and_shifts_all_tracks()
-> Result<(), Box<dyn std::error::Error>> {
    let mut app = test_app_with_project(ripple_pair_project())?;
    // Even if only the video clip is selected, linked audio is removed with it.
    app.selected_clips = BTreeSet::from([ClipId::from("v1")]);
    app.action(Action::RippleDelete);
    assert!(app.action_error().is_none(), "{:?}", app.action_error());
    let snapshot = app.snapshot();
    let project = snapshot.project();
    assert!(project.find_clip(&ClipId::from("v1")).is_none());
    assert!(project.find_clip(&ClipId::from("a1")).is_none());
    assert_eq!(clip_starts(&app, "v1"), vec![0]);
    assert_eq!(clip_starts(&app, "a1"), vec![0]);
    assert_eq!(clip_starts(&app, "t1"), vec![0]);
    assert_eq!(app.engine.undo_depth(), 1);
    app.undo()?;
    assert_eq!(clip_starts(&app, "v1"), vec![0, 2_000_000]);
    assert_eq!(clip_starts(&app, "a1"), vec![0, 2_000_000]);
    assert_eq!(clip_starts(&app, "t1"), vec![2_000_000]);
    Ok(())
}

#[test]
fn alt_trim_clamps_against_other_track_collision_and_previews_start_correctly()
-> Result<(), Box<dyn std::error::Error>> {
    use iced::keyboard::Modifiers;
    let mut app = test_app_with_project(trim_collision_project())?;
    app.set_timeline_tool(TimelineTool::Move);
    let cache = canvas::Cache::new();
    let bounds = widget_bounds();
    let viewport = app.timeline_view().viewport(bounds.width);
    let press = Point::new(
        bounds.x + viewport.time_to_x(2_000_000) - 2.0,
        track_mid_y(&app, bounds, 0),
    );
    let target = Point::new(bounds.x + viewport.time_to_x(1_000_000), press.y);
    let program = timeline_program(&app, &cache);
    let mut state = TimelineState::default();
    seed_timeline_geometry(&program, &mut state, bounds, press);
    let _ = timeline_mouse_update(
        &program,
        &mut state,
        &canvas::Event::Keyboard(iced::keyboard::Event::ModifiersChanged(Modifiers::ALT)),
        bounds,
        press,
    );
    let (message, _) = timeline_press(&program, &mut state, bounds, press).ok_or("alt press")?;
    assert_eq!(message, None);
    let (message, _) = timeline_mouse_update(
        &program,
        &mut state,
        &move_drag_event(target),
        bounds,
        target,
    )
    .ok_or("alt motion")?;
    assert_eq!(message, None);
    let _ = timeline_redraw(&program, &mut state, bounds, target);
    let preview = app.preview_override().ok_or("ripple preview")?;
    assert_eq!(preview.trim, Some((TrimEdge::End, 1_500_000)));
    let message = timeline_mouse_update(
        &program,
        &mut state,
        &canvas::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
        bounds,
        target,
    )
    .ok_or("alt release")?
    .0
    .ok_or("ripple trim commit")?;
    drop(program);
    let _ = app.update(message);
    assert!(app.action_error().is_none(), "{:?}", app.action_error());
    assert_eq!(clip_starts(&app, "t1"), vec![0, 1_500_000]);
    assert_eq!(clip_starts(&app, "t2"), vec![0, 1_500_000]);
    app.undo()?;

    // Alt+Trim(Start) preview keeps the clip at its old start with the new duration.
    let mut project = Project::new(CanvasSettings {
        fps: Rational::new(30, 1),
        ..CanvasSettings::default()
    });
    push_text_track(
        &mut project,
        "t1",
        &[
            ("clip", 1_000_000, 2_000_000),
            ("next", 3_000_000, 1_000_000),
        ],
    );
    let mut app = test_app_with_project(project)?;
    app.set_timeline_tool(TimelineTool::Move);
    let cache = canvas::Cache::new();
    let bounds = widget_bounds();
    let viewport = app.timeline_view().viewport(bounds.width);
    let start_press = Point::new(
        bounds.x + viewport.time_to_x(1_000_000) + 2.0,
        track_mid_y(&app, bounds, 0),
    );
    let start_target = Point::new(bounds.x + viewport.time_to_x(2_000_000), start_press.y);
    let program = timeline_program(&app, &cache);
    let mut state = TimelineState::default();
    seed_timeline_geometry(&program, &mut state, bounds, start_press);
    let _ = timeline_mouse_update(
        &program,
        &mut state,
        &canvas::Event::Keyboard(iced::keyboard::Event::ModifiersChanged(Modifiers::ALT)),
        bounds,
        start_press,
    );
    let (message, _) =
        timeline_press(&program, &mut state, bounds, start_press).ok_or("alt start press")?;
    assert_eq!(message, None);
    let _ = timeline_mouse_update(
        &program,
        &mut state,
        &move_drag_event(start_target),
        bounds,
        start_target,
    )
    .ok_or("alt start motion")?;
    let _ = timeline_redraw(&program, &mut state, bounds, start_target);
    let preview = app.preview_override().ok_or("ripple start preview")?;
    assert_eq!(preview.trim, Some((TrimEdge::Start, 2_000_000)));
    assert_eq!(preview.timeline_start, 1_000_000);
    assert!(
        preview.group.iter().any(|placement| {
            placement.clip_id == ClipId::from("next") && placement.timeline_start == 2_000_000
        }),
        "following clip ghost must shift left: {preview:?}"
    );
    let message = timeline_mouse_update(
        &program,
        &mut state,
        &canvas::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
        bounds,
        start_target,
    )
    .ok_or("alt start release")?
    .0
    .ok_or("ripple start commit")?;
    drop(program);
    let _ = app.update(message);
    assert!(app.action_error().is_none(), "{:?}", app.action_error());
    let snapshot = app.snapshot();
    let clip = snapshot
        .project()
        .find_clip(&ClipId::from("clip"))
        .unwrap()
        .2;
    assert_eq!(clip.timeline_start, 1_000_000);
    assert_eq!(clip.duration, 1_000_000);
    assert_eq!(clip_starts(&app, "t1"), vec![1_000_000, 2_000_000]);
    Ok(())
}

#[test]
fn clip_context_menu_offers_ripple_delete_and_link_entries()
-> Result<(), Box<dyn std::error::Error>> {
    use iced::advanced::layout;
    use iced::advanced::widget::Tree;
    ensure_test_fonts();
    let renderer = test_renderer()?;
    let size = iced::Size::new(1100.0, 760.0);
    let mut app = test_app_with_project(linked_two_track_project())?;
    app.selected_clips = BTreeSet::from([ClipId::from("video"), ClipId::from("audio")]);
    let _ = app.update(Message::Menu(
        Point::new(60.0, 120.0),
        Some(ClipId::from("audio")),
        None,
        0,
    ));
    let mut element = app.view();
    let mut tree = Tree::new(&element);
    let node = element.as_widget_mut().layout(
        &mut tree,
        &renderer,
        &layout::Limits::new(iced::Size::ZERO, size),
    );
    let mut probe = TextProbe::default();
    element
        .as_widget_mut()
        .operate(&mut tree, layout::Layout::new(&node), &renderer, &mut probe);
    let labels: Vec<String> = probe.texts.into_iter().map(|(text, _)| text).collect();
    for expected in ["Ripple Delete", "Ripple Delete (Track Only)", "Unlink"] {
        assert!(
            labels.iter().any(|text| text == expected),
            "clip menu must contain {expected}: {labels:?}"
        );
    }
    drop(element);
    let _ = app.update(Message::Action(Action::Close));
    Ok(())
}

#[test]
fn alt_trim_linked_av_pair_shrinks_extends_and_pulls_following_clips()
-> Result<(), Box<dyn std::error::Error>> {
    use iced::keyboard::Modifiers;
    let mut app = test_app_with_project(ripple_pair_project())?;
    app.set_timeline_tool(TimelineTool::Move);
    let cache = canvas::Cache::new();
    let bounds = widget_bounds();
    let viewport = app.timeline_view().viewport(bounds.width);

    // Alt+Trim(End) shrink: both video and audio trim to 1.5s and all tracks shift.
    let press = Point::new(
        bounds.x + viewport.time_to_x(2_000_000) - 2.0,
        track_mid_y(&app, bounds, 0),
    );
    let end = Point::new(bounds.x + viewport.time_to_x(1_500_000), press.y);
    let message = drive_drag(&mut app, &cache, bounds, Some(Modifiers::ALT), press, end)?
        .ok_or("linked ripple trim shrink")?;
    assert!(
        matches!(
            message,
            Message::Edit(_, _, ref command)
                if matches!(
                    command.as_ref(),
                    EditCommand::RippleTrimClips { clip_ids, edge: TrimEdge::End, new_boundary: 1_500_000, ripple_scope: RippleScope::AllUnlockedTracks }
                        if clip_ids.len() == 2
                )
        ),
        "unexpected linked ripple trim message: {message:?}"
    );
    assert!(app.action_error().is_none(), "{:?}", app.action_error());
    assert_eq!(clip_duration(&app, "v1"), 1_500_000);
    assert_eq!(clip_duration(&app, "a1"), 1_500_000);
    assert_eq!(clip_starts(&app, "v1"), vec![0, 1_500_000]);
    assert_eq!(clip_starts(&app, "a1"), vec![0, 1_500_000]);
    assert_eq!(clip_starts(&app, "t1"), vec![1_500_000]);
    assert_eq!(app.engine.undo_label(), Some("Ripple trim"));
    assert_eq!(app.engine.undo_depth(), 1);
    app.undo()?;

    // Alt+Trim(End) extend: both clips become 2.5s and following clips move right.
    let press = Point::new(
        bounds.x + viewport.time_to_x(2_000_000) - 2.0,
        track_mid_y(&app, bounds, 0),
    );
    let end = Point::new(bounds.x + viewport.time_to_x(2_500_000), press.y);
    let _ = drive_drag(&mut app, &cache, bounds, Some(Modifiers::ALT), press, end)?
        .ok_or("linked ripple trim extend")?;
    assert!(app.action_error().is_none(), "{:?}", app.action_error());
    assert_eq!(clip_duration(&app, "v1"), 2_500_000);
    assert_eq!(clip_duration(&app, "a1"), 2_500_000);
    assert_eq!(clip_starts(&app, "v1"), vec![0, 2_500_000]);
    assert_eq!(clip_starts(&app, "a1"), vec![0, 2_500_000]);
    assert_eq!(clip_starts(&app, "t1"), vec![2_500_000]);
    app.undo()?;

    // Alt+Trim(Start) shrink: both starts stay 0 and following clips shift left.
    let press = Point::new(
        bounds.x + viewport.time_to_x(0) + 2.0,
        track_mid_y(&app, bounds, 0),
    );
    let end = Point::new(bounds.x + viewport.time_to_x(500_000), press.y);
    let _ = drive_drag(&mut app, &cache, bounds, Some(Modifiers::ALT), press, end)?
        .ok_or("linked ripple trim start")?;
    assert!(app.action_error().is_none(), "{:?}", app.action_error());
    let snapshot = app.snapshot();
    let video = snapshot.project().find_clip(&ClipId::from("v1")).unwrap().2;
    let audio = snapshot.project().find_clip(&ClipId::from("a1")).unwrap().2;
    assert_eq!((video.timeline_start, video.duration), (0, 1_500_000));
    assert_eq!((audio.timeline_start, audio.duration), (0, 1_500_000));
    assert_eq!(clip_starts(&app, "v1"), vec![0, 1_500_000]);
    assert_eq!(clip_starts(&app, "a1"), vec![0, 1_500_000]);
    assert_eq!(clip_starts(&app, "t1"), vec![1_500_000]);
    app.undo()?;

    // Alt+Ctrl+Trim edits only the audio clip (TrackOnly ripple, J/L-cut).
    let press = Point::new(
        bounds.x + viewport.time_to_x(2_000_000) - 2.0,
        track_mid_y(&app, bounds, 1),
    );
    let end = Point::new(bounds.x + viewport.time_to_x(1_500_000), press.y);
    let message = drive_drag(
        &mut app,
        &cache,
        bounds,
        Some(Modifiers::ALT | Modifiers::CTRL),
        press,
        end,
    )?
    .ok_or("independent ripple trim")?;
    assert!(
        matches!(
            message,
            Message::Edit(_, _, ref command)
                if matches!(
                    command.as_ref(),
                    EditCommand::RippleTrimClip { edge: TrimEdge::End, new_boundary: 1_500_000, ripple_scope: RippleScope::TrackOnly, .. }
                )
        ),
        "unexpected independent ripple trim message: {message:?}"
    );
    assert!(app.action_error().is_none(), "{:?}", app.action_error());
    assert_eq!(clip_duration(&app, "a1"), 1_500_000);
    assert_eq!(clip_duration(&app, "v1"), 2_000_000);
    assert_eq!(clip_starts(&app, "a1"), vec![0, 1_500_000]);
    assert_eq!(clip_starts(&app, "v1"), vec![0, 2_000_000]);
    Ok(())
}

#[test]
fn ripple_delete_skips_locked_linked_partner_without_failing()
-> Result<(), Box<dyn std::error::Error>> {
    let mut project = ripple_pair_project();
    Arc::make_mut(&mut project.timeline.tracks[1]).locked = true;
    let mut app = test_app_with_project(project)?;
    app.selected_clips = BTreeSet::from([ClipId::from("v1")]);
    app.action(Action::RippleDelete);
    assert!(app.action_error().is_none(), "{:?}", app.action_error());
    let snapshot = app.snapshot();
    let project = snapshot.project();
    assert!(project.find_clip(&ClipId::from("v1")).is_none());
    assert!(project.find_clip(&ClipId::from("a1")).is_some());
    assert_eq!(
        project.find_clip(&ClipId::from("a1")).unwrap().2.link_group,
        None,
        "orphaned group on the locked partner is normalized"
    );
    assert_eq!(clip_starts(&app, "v1"), vec![0]);
    assert_eq!(clip_starts(&app, "t1"), vec![0]);
    assert_eq!(
        clip_starts(&app, "a1"),
        vec![0, 2_000_000],
        "locked track is excluded from ripple shift"
    );
    assert_eq!(app.engine.undo_depth(), 1);
    app.undo()?;
    assert_eq!(clip_starts(&app, "v1"), vec![0, 2_000_000]);
    assert_eq!(clip_starts(&app, "t1"), vec![2_000_000]);
    Ok(())
}

#[test]
fn theme_override_supports_linked_ring() -> Result<(), Box<dyn std::error::Error>> {
    use crate::theme::{HexColor, ThemeOverrides, ThemeRegistry};
    let registry = ThemeRegistry::builtin();
    let overrides = ThemeOverrides {
        values: [("nle.linked_ring".to_owned(), "#11223344".to_owned())].into(),
    };
    let tokens = registry.resolve("shadcn-zinc", &overrides)?;
    assert_eq!(tokens.nle.linked_ring, HexColor::new_rgba(17, 34, 51, 68));
    Ok(())
}
