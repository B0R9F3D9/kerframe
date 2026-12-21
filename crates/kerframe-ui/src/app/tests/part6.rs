//! Test group.

use super::*;

#[test]
fn audio_fade_handle_uses_audio_envelope_and_fallback_values()
-> Result<(), Box<dyn std::error::Error>> {
    use kerframe_core::{Asset, AssetId, AssetKind, AssetMetadata, AudioStreamInfo};
    let asset_id = AssetId::from("sound");
    let mut project = Project::new(CanvasSettings {
        fps: Rational::new(30, 1),
        ..CanvasSettings::default()
    });
    project.insert_asset(Asset::new(
        asset_id.clone(),
        AssetKind::Audio,
        "sound.wav",
        "",
        AssetMetadata {
            duration_us: 10_000_000,
            audio_streams: vec![AudioStreamInfo {
                stream_index: 0,
                codec: "pcm".into(),
                sample_rate: 48_000,
                channels: 2,
                language: None,
            }],
            ..AssetMetadata::default()
        },
    ));
    let mut track = Track::new(TrackId::from("audio"), TrackKind::Audio, "Audio");
    let mut clip = Clip::new_media(
        ClipId::from("sound-clip"),
        asset_id,
        1_000_000,
        0,
        2_000_000,
    );
    clip.video_fade_in_us = 700_000;
    clip.video_fade_out_us = 100_000;
    clip.audio.fade_in_us = 300_000;
    clip.audio.fade_out_us = 250_000;
    track.push_clip(clip);
    project.push_track(track);
    let mut app = test_app_with_project(project)?;
    let cache = canvas::Cache::new();
    let bounds = widget_bounds();
    let viewport = app.timeline_view().viewport(bounds.width);
    let handle = Point::new(bounds.x + viewport.time_to_x(1_300_000), bounds.y + 28.0);
    let program = timeline_program(&app, &cache);
    let mut state = TimelineState::default();
    seed_timeline_geometry(&program, &mut state, bounds, handle);
    let _ = timeline_press(&program, &mut state, bounds, handle).ok_or("audio press")?;
    assert_eq!(
        app.active_interactive_edit().map(|edit| edit.kind),
        Some(InteractiveEditKind::FadeDrag)
    );
    let moved = Point::new(bounds.x + viewport.time_to_x(1_600_000), bounds.y + 28.0);
    let _ = timeline_mouse_update(&program, &mut state, &move_drag_event(moved), bounds, moved)
        .ok_or("audio move")?;
    let _ = timeline_redraw(&program, &mut state, bounds, moved);
    let (message, _) = timeline_mouse_update(
        &program,
        &mut state,
        &canvas::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
        bounds,
        moved,
    )
    .ok_or("audio release")?;
    let Some(Message::Edit(_, _, command)) = message else {
        panic!("expected audio fade commit, got {message:?}");
    };
    assert!(matches!(
        command.as_ref(),
        EditCommand::SetProperty {
            change: PropertyChange::AudioFade {
                fade_in_us: 600_000,
                fade_out_us: 250_000,
                ..
            }
        }
    ));
    let _ = app.update(Message::Edit(
        app.snapshot().identity(),
        app.snapshot().revision(),
        command,
    ));
    {
        let snapshot = app.snapshot();
        let clip = &snapshot.project().timeline.tracks[0].clips[0];
        assert_eq!(clip.audio.fade_in_us, 600_000);
        assert_eq!(clip.audio.fade_out_us, 250_000);
        assert_eq!(clip.video_fade_in_us, 700_000);
        assert_eq!(clip.video_fade_out_us, 100_000);
    }
    app.undo()?;
    let snapshot = app.snapshot();
    let clip = &snapshot.project().timeline.tracks[0].clips[0];
    assert_eq!(clip.audio.fade_in_us, 300_000);
    assert_eq!(clip.audio.fade_out_us, 250_000);
    Ok(())
}

#[test]
fn single_linked_clip_copy_paste_and_delete_clear_orphaned_group()
-> Result<(), Box<dyn std::error::Error>> {
    let mut project = Project::new(CanvasSettings::default());
    push_text_track(&mut project, "t1", &[("video-only", 0, 1_000_000)]);
    push_text_track(&mut project, "t2", &[("audio-only", 0, 1_000_000)]);
    for track in &mut project.timeline.tracks {
        let track = Arc::make_mut(track);
        let clip = track.clip_mut(0).ok_or("clip")?;
        clip.link_group = Some("pair".into());
    }
    let mut app = test_app_with_project(project)?;
    app.selected_clips = BTreeSet::from([ClipId::from("video-only")]);
    app.action(Action::Copy);
    app.action(Action::Paste);
    assert!(app.action_error().is_none(), "{:?}", app.action_error());
    let pasted_group = app
        .snapshot()
        .project()
        .timeline
        .tracks
        .iter()
        .flat_map(|track| &track.clips)
        .find(|clip| clip.id != ClipId::from("video-only") && clip.id != ClipId::from("audio-only"))
        .ok_or("pasted clip")?
        .link_group
        .clone();
    assert_eq!(
        pasted_group, None,
        "single pasted member must not stay linked"
    );
    app.undo()?;

    let mut app = test_app_with_project({
        let mut project = Project::new(CanvasSettings::default());
        push_text_track(&mut project, "t1", &[("video-only", 0, 1_000_000)]);
        push_text_track(&mut project, "t2", &[("audio-only", 0, 1_000_000)]);
        for track in &mut project.timeline.tracks {
            let track = Arc::make_mut(track);
            let clip = track.clip_mut(0).ok_or("clip")?;
            clip.link_group = Some("pair".into());
        }
        project
    })?;
    app.selected_clips = BTreeSet::from([ClipId::from("video-only")]);
    app.action(Action::Delete);
    let remaining_group = app.snapshot().project().timeline.tracks[1].clips[0]
        .link_group
        .clone();
    assert_eq!(remaining_group, None);
    app.undo()?;
    assert_eq!(
        app.snapshot().project().timeline.tracks[1].clips[0].link_group,
        Some("pair".into())
    );
    Ok(())
}

#[test]
fn drag_overwrite_splits_underlying_clip_and_is_one_undo_step()
-> Result<(), Box<dyn std::error::Error>> {
    let mut project = Project::new(CanvasSettings {
        width: 64,
        height: 36,
        fps: Rational::new(30, 1),
        sample_rate: 48_000,
        color_space: kerframe_core::ColorSpace::Bt709,
    });
    push_text_track(
        &mut project,
        "t1",
        &[("a", 0, 1_000_000), ("b", 2_000_000, 2_000_000)],
    );
    let mut app = test_app_with_project(project)?;
    app.set_timeline_tool(TimelineTool::Move);
    let cache = canvas::Cache::new();
    let bounds = widget_bounds();
    let viewport = app.timeline_view().viewport(bounds.width);
    let x_at = |time_us: TimeUs| bounds.x + viewport.time_to_x(time_us);
    let geometry = crate::timeline::TrackLayout::new(&app.timeline_viewport(bounds.width), 1.);
    let y_track = bounds.y + geometry.track_top(0) + 30.0;
    let message = drive_group_drag(
        &mut app,
        &cache,
        bounds,
        Point::new(x_at(250_000), y_track),
        Point::new(x_at(2_750_000), y_track),
        None,
    )?
    .ok_or("overwrite commit")?;
    assert!(
        matches!(message, Message::MoveClips(_, _, ref commands) if commands.len() == 2),
        "unexpected overwrite message: {message:?}"
    );
    assert!(app.action_error().is_none(), "{:?}", app.action_error());
    let snapshot = app.snapshot();
    let track = &snapshot.project().timeline.tracks[0];
    let intervals: Vec<(ClipId, TimeUs, TimeUs)> = track
        .clips
        .iter()
        .map(|clip| (clip.id.clone(), clip.timeline_start, clip.timeline_end()))
        .collect();
    assert_eq!(intervals.len(), 3, "overwrite must split the covered clip");
    assert_eq!(intervals[0].1, 2_000_000);
    assert_eq!(intervals[0].2, 2_500_000);
    assert_eq!(intervals[1].0, ClipId::from("a"));
    assert_eq!((intervals[1].1, intervals[1].2), (2_500_000, 3_500_000));
    assert_eq!(intervals[2].1, 3_500_000);
    assert_eq!(intervals[2].2, 4_000_000);
    assert_eq!(app.engine.undo_depth(), 1);
    app.undo()?;
    let snapshot = app.snapshot();
    let track = &snapshot.project().timeline.tracks[0];
    assert_eq!(track.clips.len(), 2);
    assert_eq!(track.clips[0].id, ClipId::from("a"));
    assert_eq!(
        (track.clips[0].timeline_start, track.clips[0].timeline_end()),
        (0, 1_000_000)
    );
    assert_eq!(
        (track.clips[1].timeline_start, track.clips[1].timeline_end()),
        (2_000_000, 4_000_000)
    );
    Ok(())
}

#[test]
fn dragging_beyond_top_video_or_bottom_audio_track_creates_track_atomically()
-> Result<(), Box<dyn std::error::Error>> {
    use kerframe_core::{Asset, AssetId, AssetKind, AssetMetadata};
    let mut project = Project::new(CanvasSettings {
        width: 64,
        height: 36,
        fps: Rational::new(30, 1),
        sample_rate: 48_000,
        color_space: kerframe_core::ColorSpace::Bt709,
    });
    project.insert_asset(Asset::new(
        AssetId::from("video-asset"),
        AssetKind::Video,
        "v.mp4",
        "",
        AssetMetadata {
            duration_us: 5_000_000,
            width: 64,
            height: 36,
            ..AssetMetadata::default()
        },
    ));
    let mut video = Track::new(TrackId::from("v1"), TrackKind::Video, "V1");
    video.push_clip(Clip::new_media(
        ClipId::from("video-clip"),
        AssetId::from("video-asset"),
        1_000_000,
        0,
        1_000_000,
    ));
    project.push_track(video);
    let mut app = test_app_with_project(project)?;
    app.set_timeline_tool(TimelineTool::Move);
    let cache = canvas::Cache::new();
    let bounds = widget_bounds();
    let viewport = app.timeline_view().viewport(bounds.width);
    let x_at = |time_us: TimeUs| bounds.x + viewport.time_to_x(time_us);
    let geometry = crate::timeline::TrackLayout::new(&app.timeline_viewport(bounds.width), 1.);
    let y_track = bounds.y + geometry.track_top(0) + 30.0;
    let message = drive_group_drag(
        &mut app,
        &cache,
        bounds,
        Point::new(x_at(1_250_000), y_track),
        Point::new(x_at(1_250_000), bounds.y + 5.0),
        None,
    )?
    .ok_or("new video track commit")?;
    assert!(matches!(
        message,
        Message::MoveClipToNewTrack {
            kind: TrackKind::Video,
            ..
        }
    ));
    assert!(app.action_error().is_none(), "{:?}", app.action_error());
    let snapshot = app.snapshot();
    let project = snapshot.project();
    assert_eq!(project.timeline.tracks.len(), 2);
    assert!(project.timeline.tracks[0].clips.is_empty());
    assert_eq!(project.timeline.tracks[1].kind, TrackKind::Video);
    assert_eq!(project.timeline.tracks[1].clips.len(), 1);
    assert_eq!(
        project.timeline.tracks[1].clips[0].id,
        ClipId::from("video-clip")
    );
    assert_eq!(
        project.timeline.tracks[1].clips[0].timeline_start,
        1_000_000
    );
    assert_eq!(app.engine.undo_depth(), 1);
    app.undo()?;
    assert_eq!(app.snapshot().project().timeline.tracks.len(), 1);
    Ok(())
}

#[test]
fn dragging_audio_clip_below_bottom_track_creates_audio_track()
-> Result<(), Box<dyn std::error::Error>> {
    let mut app = test_app_with_project(audio_move_project())?;
    app.set_timeline_tool(TimelineTool::Move);
    let cache = canvas::Cache::new();
    let bounds = widget_bounds();
    let viewport = app.timeline_view().viewport(bounds.width);
    let x_at = |time_us: TimeUs| bounds.x + viewport.time_to_x(time_us);
    let geometry = crate::timeline::TrackLayout::new(&app.timeline_viewport(bounds.width), 1.);
    let audio_track_index = app
        .snapshot()
        .project()
        .timeline
        .tracks
        .iter()
        .position(|track| track.kind == TrackKind::Audio)
        .ok_or("audio track")?;
    let (audio_clip_top, _) = geometry.clip_vertical_range(audio_track_index);
    let press_y = bounds.y + audio_clip_top + 6.0;
    let below_y = bounds.y
        + geometry.track_top(audio_track_index)
        + geometry.track_height_at(audio_track_index)
        + 20.0;
    let message = drive_group_drag(
        &mut app,
        &cache,
        bounds,
        Point::new(x_at(500_000), press_y),
        Point::new(x_at(500_000), below_y),
        None,
    )?
    .ok_or("new audio track commit")?;
    assert!(
        matches!(
            message,
            Message::MoveClipToNewTrack {
                kind: TrackKind::Audio,
                ..
            }
        ),
        "unexpected message: {message:?}"
    );
    assert!(app.action_error().is_none(), "{:?}", app.action_error());
    let snapshot = app.snapshot();
    let tracks = &snapshot.project().timeline.tracks;
    assert_eq!(tracks.len(), 4);
    let new_track = tracks.last().ok_or("new track")?;
    assert_eq!(new_track.kind, TrackKind::Audio);
    assert_eq!(new_track.clips.len(), 1);
    assert_eq!(new_track.clips[0].id, ClipId::from("sound-clip"));
    assert_eq!(new_track.clips[0].timeline_start, 0);
    assert_eq!(app.engine.undo_depth(), 1);
    Ok(())
}

#[test]
fn menus_measure_compact_width_and_use_del_hint() -> Result<(), Box<dyn std::error::Error>> {
    ensure_test_fonts();
    let mut edit = menu::MenuWidth::new(1.0);
    edit.add("Paste Attributes", None, false);
    edit.add("Undo", Some("⌘Z"), false);
    edit.add("Redo", Some("⇧⌘Z"), false);
    let edit_width = edit.width();
    assert!(
        (152.0..=260.0).contains(&edit_width),
        "edit width {edit_width}"
    );
    assert!(
        edit_width < 212.0,
        "Edit menu should shrink below the old fixed width: {edit_width}"
    );
    let mut view = menu::MenuWidth::new(1.0);
    view.add("Quarter resolution", Some("Shift+3"), true);
    let view_width = view.width();
    assert!(view_width >= edit_width);
    assert!(view_width <= 260.0);
    assert_eq!(App::menu_hint("Delete", None), "Del");
    assert_eq!(App::menu_hint("Paste Attributes", None), "");
    let mut app = test_app_with_project(Project::new(CanvasSettings::default()))?;
    let _ = app.update(Message::TopMenu(TopMenu::Edit));
    assert_eq!(app.active_menu, Some(TopMenu::Edit));
    Ok(())
}
#[test]
fn top_menu_hover_safe_triangle_and_grace_timer_state_machine()
-> Result<(), Box<dyn std::error::Error>> {
    ensure_test_fonts();
    let mut app = test_app_with_project(Project::new(CanvasSettings::default()))?;
    app.settings.recent_projects = vec![
        kerframe_core::RecentProject {
            path: PathBuf::from("/tmp/one.kerframe.json"),
            opened_at_unix_s: 1,
        },
        kerframe_core::RecentProject {
            path: PathBuf::from("/tmp/two.kerframe.json"),
            opened_at_unix_s: 2,
        },
    ];
    let _ = app.update(Message::WindowResized(iced::Size::new(1280.0, 800.0)));

    // Closed menu: hover never opens anything and emits no cursor state changes.
    let closed_gen = app.submenu_timer_gen;
    let _ = app.update(Message::TopMenuHover(TopMenu::Edit));
    assert_eq!(app.active_menu, None);
    assert_eq!(app.submenu_open, None);
    assert_eq!(app.submenu_timer_gen, closed_gen);

    let _ = app.update(Message::TopMenu(TopMenu::File));
    assert_eq!(app.active_menu, Some(TopMenu::File));
    assert_eq!(app.submenu_open, None);
    let _ = app.update(Message::TopMenu(TopMenu::File));
    assert_eq!(
        app.active_menu, None,
        "repeat click on the open item closes it"
    );
    let _ = app.update(Message::TopMenu(TopMenu::File));

    let layout = app.top_menu_layout();
    let row_point = Point::new(
        layout.open_recent_row.x + 10.0,
        layout.open_recent_row.y + layout.open_recent_row.height * 0.5,
    );
    let _ = app.update(Message::TopMenuCursor(row_point));
    assert_eq!(app.submenu_open, Some(SubmenuId::OpenRecent));
    assert_eq!(app.pending_parent_hover, None);
    assert!(!app.submenu_timer_pending);
    let triangle = app.safe_triangle.ok_or("row hover builds safe triangle")?;
    assert!((triangle.anchor.x - row_point.x).abs() < 0.001);

    // Moving through the safe triangle keeps the submenu even over a File item.
    let save = layout
        .item_rect(MenuItemId::Save)
        .ok_or("save item geometry")?;
    let save_point = Point::new(save.x + save.width - 4.0, save.center_y());
    assert!(save.contains(save_point));
    assert!(triangle.contains(save_point));
    let _ = app.update(Message::TopMenuCursor(save_point));
    assert_eq!(
        app.submenu_open,
        Some(SubmenuId::OpenRecent),
        "traversing other parent rows inside the triangle keeps the submenu"
    );
    assert_eq!(app.pending_parent_hover, None);
    assert!(!app.submenu_timer_pending);
    assert_eq!(app.safe_triangle.map(|tri| tri.anchor), Some(save_point));

    let inside_triangle = Point::new(
        layout.submenu.x - 2.0,
        layout.open_recent_row.y + layout.open_recent_row.height + 12.0,
    );
    assert!(!layout.submenu.contains(inside_triangle));
    assert!(!layout.open_recent_row.contains(inside_triangle));
    let advanced = app.safe_triangle.ok_or("updated triangle")?;
    assert!(advanced.contains(inside_triangle));
    let _ = app.update(Message::TopMenuCursor(inside_triangle));
    assert_eq!(app.submenu_open, Some(SubmenuId::OpenRecent));
    assert_eq!(
        app.safe_triangle.map(|tri| tri.anchor),
        Some(inside_triangle)
    );

    // Leaving row/submenu/triangle starts one grace timer with the current generation.
    let export = layout
        .item_rect(MenuItemId::ExportStill)
        .ok_or("export item geometry")?;
    let outside_point = export.center();
    let _ = app.update(Message::TopMenuCursor(outside_point));
    assert_eq!(app.pending_parent_hover, Some(MenuItemId::ExportStill));
    assert!(app.submenu_timer_pending);
    let grace_gen = app.submenu_timer_gen;
    let _ = app.update(Message::TopMenuCursor(Point::new(
        outside_point.x + 1.0,
        outside_point.y,
    )));
    assert!(app.submenu_timer_pending);
    assert_eq!(app.submenu_timer_gen, grace_gen, "one timer per exit");

    // Returning into the submenu cancels that timer and invalidates its generation.
    let submenu_point = layout.submenu.center();
    let _ = app.update(Message::TopMenuCursor(submenu_point));
    assert_eq!(app.submenu_open, Some(SubmenuId::OpenRecent));
    assert_eq!(app.pending_parent_hover, None);
    assert!(!app.submenu_timer_pending);
    assert_ne!(app.submenu_timer_gen, grace_gen);
    let _ = app.update(Message::SubmenuGraceElapsed {
        generation: grace_gen,
    });
    assert_eq!(
        app.submenu_open,
        Some(SubmenuId::OpenRecent),
        "stale grace generation must be ignored"
    );

    // Exit again; only the new generation closes the submenu.
    let _ = app.update(Message::TopMenuCursor(outside_point));
    assert!(app.submenu_timer_pending);
    let second_gen = app.submenu_timer_gen;
    assert_ne!(second_gen, grace_gen);
    let _ = app.update(Message::SubmenuGraceElapsed {
        generation: grace_gen,
    });
    assert_eq!(app.submenu_open, Some(SubmenuId::OpenRecent));
    let _ = app.update(Message::SubmenuGraceElapsed {
        generation: second_gen,
    });
    assert_eq!(app.submenu_open, None);
    assert_eq!(app.safe_triangle, None);
    assert_eq!(app.active_menu, Some(TopMenu::File));

    // Hovering another top-bar item switches immediately and cancels the submenu.
    let _ = app.update(Message::TopMenuCursor(row_point));
    assert_eq!(app.submenu_open, Some(SubmenuId::OpenRecent));
    let _ = app.update(Message::TopMenuCursor(Point::new(60.0, 10.0)));
    assert_eq!(app.active_menu, Some(TopMenu::Edit));
    assert_eq!(app.submenu_open, None);
    assert_eq!(app.safe_triangle, None);
    let _ = app.update(Message::TopMenuHover(TopMenu::View));
    assert_eq!(app.active_menu, Some(TopMenu::View));
    let _ = app.update(Message::TopMenu(TopMenu::View));
    assert_eq!(app.active_menu, None);

    // Escape closes the submenu first, then the main menu.
    let _ = app.update(Message::TopMenu(TopMenu::File));
    let _ = app.update(Message::TopMenuCursor(row_point));
    assert_eq!(app.submenu_open, Some(SubmenuId::OpenRecent));
    let _ = app.update(Message::Action(Action::Close));
    assert_eq!(app.submenu_open, None);
    assert_eq!(app.active_menu, Some(TopMenu::File));
    let _ = app.update(Message::Action(Action::Close));
    assert_eq!(app.active_menu, None);
    Ok(())
}

#[test]
fn widget_ruler_scrub_during_playback_pauses_and_rearms_once_without_locate_spam()
-> Result<(), Box<dyn std::error::Error>> {
    let mut project = Project::new(CanvasSettings {
        width: 64,
        height: 36,
        fps: Rational::new(30, 1),
        sample_rate: 48_000,
        color_space: kerframe_core::ColorSpace::Bt709,
    });
    push_text_track(&mut project, "t1", &[("title", 0, 8_000_000)]);
    let mut app = test_app_with_project(project)?;
    let _ = app.update(Message::TogglePlayback);
    assert!(app.transport().is_playing());
    let _ = app.transport().take_test_command_log();

    let cache = canvas::Cache::new();
    let widget = TimelineWidget::new(timeline_program(&app, &cache));
    let mut state = TimelineState::default();
    let bounds = widget_bounds();
    let mut messages = Vec::new();
    seed_widget_geometry(&widget, &mut state, &mut app, bounds, &mut messages)?;
    let viewport = app.timeline_view().viewport(bounds.width);
    let ruler_y = bounds.y + 10.0;
    let press_time = 500_000;
    let press_point = Point::new(bounds.x + viewport.time_to_x(press_time), ruler_y);
    let press = widget_event(
        &widget,
        &mut state,
        &mouse_event(mouse::Event::ButtonPressed(mouse::Button::Left)),
        bounds,
        mouse::Cursor::Available(press_point),
        &mut messages,
    );
    assert!(press.captured);
    assert!(!app.transport().is_playing(), "ruler press pauses audio");
    assert_eq!(app.transport().playhead_us(), press_time);
    let commands = app.transport().take_test_command_log();
    assert!(
        matches!(
            commands.as_slice(),
            [kerframe_audio::PlaybackCommand::Pause]
        ),
        "only Pause on press: {commands:?}"
    );

    for pointer_time in [1_000_000, 2_000_000] {
        let point = Point::new(bounds.x + viewport.time_to_x(pointer_time), ruler_y);
        let moved = widget_event(
            &widget,
            &mut state,
            &mouse_event(mouse::Event::CursorMoved { position: point }),
            bounds,
            mouse::Cursor::Available(point),
            &mut messages,
        );
        assert!(moved.captured);
        let redraw = widget_event(
            &widget,
            &mut state,
            &redraw_event(),
            bounds,
            mouse::Cursor::Available(point),
            &mut messages,
        );
        assert!(!redraw.captured);
        assert_eq!(app.transport().playhead_us(), pointer_time);
        assert!(
            app.transport().take_test_command_log().is_empty(),
            "drag moves must not emit Locate or Pause commands"
        );
        assert!(messages.is_empty());
    }
    let release_time = 2_500_000;
    let release_point = Point::new(bounds.x + viewport.time_to_x(release_time), ruler_y);
    let release = widget_event(
        &widget,
        &mut state,
        &mouse_event(mouse::Event::ButtonReleased(mouse::Button::Left)),
        bounds,
        mouse::Cursor::Available(release_point),
        &mut messages,
    );
    assert!(release.captured);
    assert!(messages.is_empty());
    assert!(!state.is_scrubbing());
    assert!(app.transport().is_playing());
    assert_eq!(app.transport().anchor_us(), release_time);
    assert!(app.transport().playhead_us() >= release_time);
    let commands = app.transport().take_test_command_log();
    assert_eq!(
        commands.len(),
        2,
        "drag release arms exactly once: {commands:?}"
    );
    let token = match commands[0] {
        kerframe_audio::PlaybackCommand::Arm {
            timeline_us, token, ..
        } => {
            assert_eq!(timeline_us, release_time);
            token
        }
        ref other => return Err(format!("expected Arm, got {other:?}").into()),
    };
    assert_eq!(
        commands[1],
        kerframe_audio::PlaybackCommand::StartArmed { token }
    );

    // A quick ruler click during playback equally pauses on press and arms once on release.
    let click_time = 3_000_000;
    let click_point = Point::new(bounds.x + viewport.time_to_x(click_time), ruler_y);
    let press = widget_event(
        &widget,
        &mut state,
        &mouse_event(mouse::Event::ButtonPressed(mouse::Button::Left)),
        bounds,
        mouse::Cursor::Available(click_point),
        &mut messages,
    );
    assert!(press.captured);
    assert!(!app.transport().is_playing());
    let commands = app.transport().take_test_command_log();
    assert!(matches!(
        commands.as_slice(),
        [kerframe_audio::PlaybackCommand::Pause]
    ));
    let release = widget_event(
        &widget,
        &mut state,
        &mouse_event(mouse::Event::CursorMoved {
            position: click_point,
        }),
        bounds,
        mouse::Cursor::Available(click_point),
        &mut messages,
    );
    assert!(release.captured);
    let release = widget_event(
        &widget,
        &mut state,
        &mouse_event(mouse::Event::ButtonReleased(mouse::Button::Left)),
        bounds,
        mouse::Cursor::Available(click_point),
        &mut messages,
    );
    assert!(release.captured);
    assert!(messages.is_empty());
    assert!(app.transport().is_playing());
    assert_eq!(app.transport().anchor_us(), click_time);
    assert!(app.transport().playhead_us() >= click_time);
    let commands = app.transport().take_test_command_log();
    assert_eq!(
        commands.len(),
        2,
        "click release arms exactly once: {commands:?}"
    );
    let token = match commands[0] {
        kerframe_audio::PlaybackCommand::Arm {
            timeline_us, token, ..
        } => {
            assert_eq!(timeline_us, click_time);
            token
        }
        ref other => return Err(format!("expected Arm, got {other:?}").into()),
    };
    assert_eq!(
        commands[1],
        kerframe_audio::PlaybackCommand::StartArmed { token }
    );
    Ok(())
}
#[test]
fn runtime_event_message_ignores_captured_text_input_shortcuts() {
    use iced::keyboard::key::{Code, Physical};
    use iced::keyboard::{Event as KeyEvent, Key, Location, Modifiers};
    let space = iced::Event::Keyboard(KeyEvent::KeyPressed {
        key: Key::Named(iced::keyboard::key::Named::Space),
        modified_key: Key::Named(iced::keyboard::key::Named::Space),
        physical_key: Physical::Code(Code::Space),
        location: Location::Standard,
        modifiers: Modifiers::empty(),
        text: Some(" ".into()),
        repeat: false,
    });
    let window = iced::window::Id::unique();
    assert!(
        runtime_event_message(space.clone(), iced::event::Status::Captured, window).is_none(),
        "shortcuts must not fire while a text input captures the key"
    );
    assert_eq!(
        runtime_event_message(space, iced::event::Status::Ignored, window),
        Some(Message::TogglePlayback)
    );
}

#[test]
fn source_controls_do_not_overlap_player_or_timeline_for_video_and_still()
-> Result<(), Box<dyn std::error::Error>> {
    use iced::advanced::layout;
    use iced::advanced::widget::Tree;
    use std::any::Any;
    use std::marker::PhantomData;

    #[derive(Default)]
    struct BoundsProbe {
        player: Option<Rectangle>,
        controls: Option<Rectangle>,
        scrubber: Option<Rectangle>,
        timecode: Option<Rectangle>,
        buttons: Option<Rectangle>,
        timeline: Option<Rectangle>,
    }
    impl iced::advanced::widget::Operation for BoundsProbe {
        fn traverse(
            &mut self,
            operate: &mut dyn FnMut(&mut dyn iced::advanced::widget::Operation),
        ) {
            operate(self);
        }
        fn custom(&mut self, _: Option<&iced::widget::Id>, bounds: Rectangle, state: &mut dyn Any) {
            if state.is::<PhantomData<browser::PlayerTag>>() {
                self.player = Some(bounds);
            } else if state.is::<PhantomData<browser::SourceControlsTag>>() {
                self.controls = Some(bounds);
            } else if state.is::<PhantomData<browser::SourceScrubberTag>>() {
                self.scrubber = Some(bounds);
            } else if state.is::<PhantomData<browser::SourceTimecodeTag>>() {
                self.timecode = Some(bounds);
            } else if state.is::<PhantomData<browser::SourceButtonsTag>>() {
                self.buttons = Some(bounds);
            } else if state.is::<PhantomData<browser::TimelineAreaTag>>() {
                self.timeline = Some(bounds);
            }
        }
    }
    fn overlaps(a: Rectangle, b: Rectangle) -> bool {
        a.x < b.x + b.width && b.x < a.x + a.width && a.y < b.y + b.height && b.y < a.y + a.height
    }

    ensure_test_fonts();
    let mut renderer = test_renderer()?;
    let size = iced::Size::new(1200.0, 800.0);
    for (kind, name) in [
        (kerframe_core::AssetKind::Video, "source.mp4"),
        (kerframe_core::AssetKind::Image, "source.png"),
    ] {
        let mut app = test_app_with_project(Project::new(CanvasSettings::default()))?;
        app.show_welcome = false;
        let metadata = kerframe_core::AssetMetadata {
            duration_us: 2_000_000,
            width: 640,
            height: 360,
            fps: Some(Rational::new(30, 1)),
            ..Default::default()
        };
        app.open_source(kerframe_core::Asset::new(
            "source".into(),
            kind,
            name,
            format!("/tmp/{name}"),
            metadata,
        ));
        let mut element = app.view();
        let mut tree = Tree::new(&element);
        let node = element.as_widget_mut().layout(
            &mut tree,
            &renderer,
            &layout::Limits::new(iced::Size::ZERO, size),
        );
        let mut probe = BoundsProbe::default();
        element.as_widget_mut().operate(
            &mut tree,
            layout::Layout::new(&node),
            &renderer,
            &mut probe,
        );
        let player = probe.player.ok_or("missing player bounds")?;
        let controls = probe.controls.ok_or("missing source controls bounds")?;
        let timeline = probe.timeline.ok_or("missing timeline bounds")?;
        assert!(
            player.y + player.height <= controls.y + 0.01,
            "{kind:?}: player {player:?} overlaps source controls {controls:?}"
        );
        assert!(
            controls.y + controls.height <= timeline.y + 0.01,
            "{kind:?}: source controls {controls:?} overlaps timeline {timeline:?}"
        );
        assert!(
            controls.y >= player.y && controls.height < player.height,
            "{kind:?}: source controls must shrink below the fill player"
        );
        if kind == kerframe_core::AssetKind::Video {
            let scrubber = probe.scrubber.ok_or("missing scrubber bounds")?;
            let timecode = probe.timecode.ok_or("missing timecode bounds")?;
            let buttons = probe.buttons.ok_or("missing source buttons bounds")?;
            assert!(
                (scrubber.height - 18.0 * app.tokens.ui_scale).abs() < 0.01,
                "scrubber is a pure 18px bar: {scrubber:?}"
            );
            assert!(!overlaps(scrubber, timecode));
            assert!(!overlaps(scrubber, buttons));
            assert!(!overlaps(timecode, buttons));
            assert!(scrubber.y + scrubber.height <= timecode.y + 0.01);
            assert!(timecode.y + timecode.height <= buttons.y + 0.01);
            for inner in [scrubber, timecode, buttons] {
                assert!(
                    inner.y >= controls.y
                        && inner.y + inner.height <= controls.y + controls.height + 0.01,
                    "{kind:?}: inner {inner:?} escapes controls {controls:?}"
                );
            }
        }
        element.as_widget().draw(
            &tree,
            &mut renderer,
            &app.theme(),
            &iced::advanced::renderer::Style::default(),
            layout::Layout::new(&node),
            mouse::Cursor::Unavailable,
            &node.bounds(),
        );
    }
    Ok(())
}
