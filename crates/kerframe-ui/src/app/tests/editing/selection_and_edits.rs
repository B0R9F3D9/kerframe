use super::*;
use crate::panes::timeline::TrackLayout;
use iced::advanced::layout;
use iced::advanced::widget::Tree;
use iced::keyboard::Modifiers;
use kerframe_core::Animated;

fn multi_select_app() -> Result<App, Box<dyn std::error::Error>> {
    let project = project_with_clips(
        Rational::new(30, 1),
        &[
            ("a", 1_000_000, 1_000_000),
            ("b", 2_500_000, 1_000_000),
            ("c", 4_000_000, 1_000_000),
        ],
    );
    test_app_with_project(project)
}

#[test]
fn multi_selection_clicks_select_range_and_toggle() -> Result<(), Box<dyn std::error::Error>> {
    let mut app = multi_select_app()?;
    let cache = canvas::Cache::new();
    let bounds = widget_bounds();
    let viewport = app.timeline_view().viewport(bounds.width);
    let point =
        |time_us: TimeUs| Point::new(bounds.x + viewport.time_to_x(time_us), bounds.y + 50.0);
    let program = timeline_program(&app, &cache);
    let mut state = TimelineState::default();
    seed_timeline_geometry(&program, &mut state, bounds, point(1_200_000));
    let (message, _) =
        timeline_press(&program, &mut state, bounds, point(1_200_000)).ok_or("plain press")?;
    assert!(message.is_none());
    let (message, _) =
        timeline_release(&program, &mut state, bounds, point(1_200_000)).ok_or("release")?;
    assert_eq!(message, Some(Message::Select(Some(ClipId::from("a")))));
    let _ = app.update(message.ok_or("select")?);
    assert_eq!(app.selected_clips, BTreeSet::from([ClipId::from("a")]));
    let _ = timeline_mouse_update(
        &program,
        &mut state,
        &canvas::Event::Keyboard(iced::keyboard::Event::ModifiersChanged(Modifiers::SHIFT)),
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
    let _ = timeline_mouse_update(
        &program,
        &mut state,
        &canvas::Event::Keyboard(iced::keyboard::Event::ModifiersChanged(Modifiers::CTRL)),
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
    Ok(())
}

#[test]
fn group_toggle_delete_and_marquee_use_single_transaction() -> Result<(), Box<dyn std::error::Error>>
{
    let mut app = multi_select_app()?;
    app.selected_clips = BTreeSet::from([ClipId::from("a"), ClipId::from("c")]);
    app.selection_anchor = Some(ClipId::from("a"));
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

    let cache = canvas::Cache::new();
    let bounds = widget_bounds();
    let viewport = app.timeline_view().viewport(bounds.width);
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
    let (message, _) =
        timeline_release(&program, &mut state, bounds, end).ok_or("marquee release")?;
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
    let geometry = TrackLayout::new(&viewport, 1.0);
    let mut y = geometry.ruler_height;
    for index in [4, 2, 0, 1, 3] {
        assert_eq!(geometry.track_top(index), y);
        y += geometry.track_height_at(index);
        assert_eq!(geometry.track_index_at_y(y - 1.0), index);
    }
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
        Animated::Static(0.7)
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
