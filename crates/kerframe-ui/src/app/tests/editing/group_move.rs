use super::*;
use kerframe_core::PropertyChange;

fn group_move_fixture() -> Result<(App, canvas::Cache, Rectangle), Box<dyn std::error::Error>> {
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
        &[("z", 1_000_000, 1_000_000), ("a", 2_000_000, 1_000_000)],
    );
    push_text_track(&mut project, "t2", &[]);
    push_text_track(&mut project, "t3", &[]);
    let mut app = test_app_with_project(project)?;
    app.selected_clips = BTreeSet::from([ClipId::from("a"), ClipId::from("z")]);
    app.selection_anchor = Some(ClipId::from("z"));
    app.set_timeline_tool(TimelineTool::Move);
    Ok((app, canvas::Cache::new(), widget_bounds()))
}

fn track_starts(app: &App, track: &str) -> Vec<(String, TimeUs)> {
    let snapshot = app.snapshot();
    snapshot
        .project()
        .find_track(&TrackId::from(track))
        .map(|(_, t)| {
            t.clips
                .iter()
                .map(|c| (c.id.as_str().to_owned(), c.timeline_start))
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn ui_group_move_adjacent_clips_moves_and_undo_redo() -> Result<(), Box<dyn std::error::Error>> {
    let (mut app, cache, bounds) = group_move_fixture()?;
    let viewport = app.timeline_view().viewport(bounds.width);
    let x_at = |time_us: TimeUs| bounds.x + viewport.time_to_x(time_us);
    let geometry =
        crate::panes::timeline::TrackLayout::new(&app.timeline_viewport(bounds.width), 1.);
    let y_track = |index: usize| bounds.y + geometry.track_top(index) + 50.;
    let message = drive_group_drag(
        &mut app,
        &cache,
        bounds,
        Point::new(x_at(1_200_000), y_track(0)),
        Point::new(x_at(1_700_000), y_track(0)),
        Some((ClipId::from("z"), ClipId::from("a"))),
    )?
    .ok_or("move right commit")?;
    assert!(matches!(message, Message::MoveClips(_, _, ref commands) if commands.len() == 2));
    assert!(app.action_error().is_none());
    assert_eq!(
        track_starts(&app, "t1"),
        vec![("z".into(), 1_500_000), ("a".into(), 2_500_000),]
    );
    assert_eq!(app.engine.undo_depth(), 1);
    let message = drive_group_drag(
        &mut app,
        &cache,
        bounds,
        Point::new(x_at(1_700_000), y_track(0)),
        Point::new(x_at(1_200_000), y_track(0)),
        Some((ClipId::from("z"), ClipId::from("a"))),
    )?
    .ok_or("move left commit")?;
    assert!(matches!(message, Message::MoveClips(..)));
    assert!(app.action_error().is_none());
    assert_eq!(
        track_starts(&app, "t1"),
        vec![("z".into(), 1_000_000), ("a".into(), 2_000_000)]
    );
    assert_eq!(app.engine.undo_depth(), 2);
    app.undo()?;
    assert_eq!(
        track_starts(&app, "t1"),
        vec![("z".into(), 1_500_000), ("a".into(), 2_500_000)]
    );
    app.redo()?;
    assert_eq!(
        track_starts(&app, "t1"),
        vec![("z".into(), 1_000_000), ("a".into(), 2_000_000)]
    );
    Ok(())
}

#[test]
fn ui_group_move_moves_selection_across_tracks_and_undo() -> Result<(), Box<dyn std::error::Error>>
{
    let (mut app, cache, bounds) = group_move_fixture()?;
    let viewport = app.timeline_view().viewport(bounds.width);
    let x_at = |time_us: TimeUs| bounds.x + viewport.time_to_x(time_us);
    let geometry =
        crate::panes::timeline::TrackLayout::new(&app.timeline_viewport(bounds.width), 1.);
    let y_track = |index: usize| bounds.y + geometry.track_top(index) + 50.;
    drive_group_drag(
        &mut app,
        &cache,
        bounds,
        Point::new(x_at(1_200_000), y_track(0)),
        Point::new(x_at(1_200_000), y_track(1)),
        Some((ClipId::from("z"), ClipId::from("a"))),
    )?
    .ok_or("V1->V2 commit")?;
    assert!(app.action_error().is_none(), "{:?}", app.action_error());
    assert!(track_starts(&app, "t1").is_empty());
    assert_eq!(
        track_starts(&app, "t2"),
        vec![("z".into(), 1_000_000), ("a".into(), 2_000_000)]
    );
    drive_group_drag(
        &mut app,
        &cache,
        bounds,
        Point::new(x_at(1_200_000), y_track(1)),
        Point::new(x_at(1_200_000), y_track(2)),
        Some((ClipId::from("z"), ClipId::from("a"))),
    )?
    .ok_or("V2->V3 commit")?;
    assert!(app.action_error().is_none());
    assert!(track_starts(&app, "t2").is_empty());
    assert_eq!(
        track_starts(&app, "t3"),
        vec![("z".into(), 1_000_000), ("a".into(), 2_000_000)]
    );
    drive_group_drag(
        &mut app,
        &cache,
        bounds,
        Point::new(x_at(1_200_000), y_track(2)),
        Point::new(x_at(1_200_000), y_track(1)),
        Some((ClipId::from("z"), ClipId::from("a"))),
    )?
    .ok_or("V3->V2 commit")?;
    assert!(track_starts(&app, "t3").is_empty());
    assert_eq!(
        track_starts(&app, "t2"),
        vec![("z".into(), 1_000_000), ("a".into(), 2_000_000)]
    );
    app.undo()?;
    assert!(track_starts(&app, "t2").is_empty());
    assert_eq!(
        track_starts(&app, "t3"),
        vec![("z".into(), 1_000_000), ("a".into(), 2_000_000)]
    );
    app.undo()?;
    assert!(track_starts(&app, "t3").is_empty());
    assert_eq!(
        track_starts(&app, "t2"),
        vec![("z".into(), 1_000_000), ("a".into(), 2_000_000)]
    );
    app.undo()?;
    assert!(track_starts(&app, "t2").is_empty());
    assert_eq!(
        track_starts(&app, "t1"),
        vec![("z".into(), 1_000_000), ("a".into(), 2_000_000)]
    );
    Ok(())
}

#[test]
fn locked_tracks_are_excluded_from_range_marquee_and_pruned_from_stale_selection()
-> Result<(), Box<dyn std::error::Error>> {
    let mut project = Project::new(CanvasSettings {
        width: 64,
        height: 36,
        fps: Rational::new(30, 1),
        sample_rate: 48_000,
        color_space: kerframe_core::ColorSpace::Bt709,
    });
    push_text_track(&mut project, "t1", &[("a", 1_000_000, 1_000_000)]);
    push_text_track(&mut project, "t2", &[("b", 1_000_000, 1_000_000)]);
    push_text_track(&mut project, "t3", &[("c", 1_000_000, 1_000_000)]);
    Arc::make_mut(&mut project.timeline.tracks[1]).locked = true;
    let mut app = test_app_with_project(project)?;
    // Shift-range from a to c skips the locked track b.
    let _ = app.update(Message::Select(Some(ClipId::from("a"))));
    let _ = app.update(Message::SelectRange(ClipId::from("c")));
    assert_eq!(
        app.selected_clips,
        BTreeSet::from([ClipId::from("a"), ClipId::from("c")])
    );
    // Marquee skips locked tracks too.
    app.set_timeline_tool(TimelineTool::Move);
    let _ = app.update(Message::Select(None));
    let cache = canvas::Cache::new();
    let bounds = widget_bounds();
    let program = timeline_program(&app, &cache);
    let mut state = TimelineState::default();
    let start = Point::new(bounds.x + 40.0, bounds.y + 30.0);
    let end = Point::new(bounds.x + 400.0, bounds.y + 220.0);
    seed_timeline_geometry(&program, &mut state, bounds, start);
    let _ = timeline_press(&program, &mut state, bounds, start).ok_or("marquee press")?;
    let _ = timeline_mouse_update(&program, &mut state, &move_drag_event(end), bounds, end)
        .ok_or("marquee move")?;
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
        panic!("expected box select, got {message:?}");
    };
    assert_eq!(
        ids.into_iter().collect::<BTreeSet<_>>(),
        BTreeSet::from([ClipId::from("a"), ClipId::from("c")])
    );
    // Locking a track prunes stale selection and updates the anchor.
    app.selected_clips = BTreeSet::from([ClipId::from("a"), ClipId::from("b"), ClipId::from("c")]);
    app.selection_anchor = Some(ClipId::from("a"));
    let _ = app.update(Message::Property(Box::new(PropertyChange::TrackLocked {
        track_id: TrackId::from("t1"),
        locked: true,
    })));
    assert_eq!(app.selected_clips, BTreeSet::from([ClipId::from("c")]));
    assert_eq!(app.selection_anchor, Some(ClipId::from("c")));
    Ok(())
}

#[test]
fn rejected_move_clips_cancels_transient_preview_override() -> Result<(), Box<dyn std::error::Error>>
{
    let mut project = Project::new(CanvasSettings {
        width: 64,
        height: 36,
        fps: Rational::new(30, 1),
        sample_rate: 48_000,
        color_space: kerframe_core::ColorSpace::Bt709,
    });
    push_text_track(&mut project, "t1", &[("a", 1_000_000, 1_000_000)]);
    push_text_track(&mut project, "t2", &[("b", 3_000_000, 1_000_000)]);
    Arc::make_mut(&mut project.timeline.tracks[1]).locked = true;
    let mut app = test_app_with_project(project)?;
    let placement = PreviewOverride {
        video_fade: None,
        group: Vec::new(),
        trim: None,
        clip_id: ClipId::from("a"),
        source_start: 1_000_000,
        target_track_id: TrackId::from("t2"),
        timeline_start: 5_000_000,
        position: None,
        scale: None,
        rotation: None,
        crop: None,
        fit: None,
    };
    let _ = begin_move_preview(&app, placement);
    assert!(app.preview_override().is_some());
    let identity = app.snapshot().identity();
    let revision = app.snapshot().revision();
    let _ = app.update(Message::MoveClips(
        identity,
        revision,
        vec![EditCommand::MoveClip {
            clip_id: ClipId::from("a"),
            target_track_id: TrackId::from("t2"),
            timeline_start: 5_000_000,
        }],
    ));
    assert!(app.action_error().is_some());
    assert!(app.preview_override().is_none());
    assert!(app.active_interactive_edit().is_none());
    assert_eq!(app.snapshot().revision(), revision);
    Ok(())
}
#[test]
fn gap_menu_offers_scopes_only_for_real_gap_and_clears_on_history_changes()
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
    let has_gap_action = |app: &App| -> bool {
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
        probe
            .texts
            .iter()
            .any(|(text, _)| text == "Ripple Delete Gap")
    };
    let open_gap_menu = |app: &mut App, time: TimeUs| {
        let _ = app.update(Message::GapMenu(
            Point::new(60.0, 120.0),
            Some(TrackId::from("t1")),
            time,
        ));
    };
    // Real gap between a and b: the action is shown.
    open_gap_menu(&mut app, 1_500_000);
    assert!(has_gap_action(&app));
    let _ = app.update(Message::Action(Action::Close));
    // Inside a clip.
    open_gap_menu(&mut app, 500_000);
    assert!(!has_gap_action(&app));
    let _ = app.update(Message::Action(Action::Close));
    // After the last clip.
    open_gap_menu(&mut app, 5_000_000);
    assert!(!has_gap_action(&app));
    let _ = app.update(Message::Action(Action::Close));
    // Locked track.
    app.set_track_locked(TrackId::from("t1"), true);
    open_gap_menu(&mut app, 1_500_000);
    assert!(!has_gap_action(&app));
    let _ = app.update(Message::Action(Action::Close));
    app.set_track_locked(TrackId::from("t1"), false);

    // Exact raw click time just before clip b is not rounded into the clip boundary.
    let cache = canvas::Cache::new();
    let bounds = widget_bounds();
    let program = timeline_program(&app, &cache);
    let viewport = app.timeline_view().viewport(bounds.width);
    let mut state = TimelineState::default();
    let raw_time = 2_990_000;
    let point = Point::new(bounds.x + viewport.time_to_x(raw_time), bounds.y + 50.0);
    seed_timeline_geometry(&program, &mut state, bounds, point);
    let (message, _) = timeline_mouse_update(
        &program,
        &mut state,
        &canvas::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Right)),
        bounds,
        point,
    )
    .ok_or("right click gap")?;
    let Some(Message::GapMenu(_, Some(track), time)) = message else {
        panic!("expected gap menu, got {message:?}");
    };
    assert_eq!(track, TrackId::from("t1"));
    assert!(
        (1_000_000..3_000_000).contains(&time),
        "raw gap time {time} must not round into clip b"
    );
    let _ = app.update(Message::GapMenu(point, Some(track), time));
    assert!(has_gap_action(&app));

    // History transitions and project loads close the gap menu.
    let _ = app.update(Message::Property(Box::new(
        PropertyChange::TransformScale {
            clip_id: ClipId::from("a"),
            value: 1.2,
        },
    )));
    open_gap_menu(&mut app, 1_500_000);
    app.undo()?;
    assert!(app.gap_menu.is_none());
    open_gap_menu(&mut app, 1_500_000);
    app.redo()?;
    assert!(app.gap_menu.is_none());
    open_gap_menu(&mut app, 1_500_000);
    app.load_project(project_with_clips(
        Rational::new(30, 1),
        &[("a", 0, 1_000_000), ("b", 3_000_000, 1_000_000)],
    ))?;
    assert!(app.gap_menu.is_none());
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
    let geometry =
        crate::panes::timeline::TrackLayout::new(&app.timeline_viewport(bounds.width), 1.);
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
    let geometry =
        crate::panes::timeline::TrackLayout::new(&app.timeline_viewport(bounds.width), 1.);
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
    let geometry =
        crate::panes::timeline::TrackLayout::new(&app.timeline_viewport(bounds.width), 1.);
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
