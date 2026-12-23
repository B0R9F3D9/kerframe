//! Test group.

use super::*;

#[test]
fn single_command_paste_attributes_breaks_series_on_both_sides()
-> Result<(), Box<dyn std::error::Error>> {
    use kerframe_core::{Animated, PropertyChange};
    let mut project = project_with_clips(
        Rational::new(30, 1),
        &[("a", 0, 2_000_000), ("b", 3_000_000, 2_000_000)],
    );
    {
        let track = Arc::make_mut(&mut project.timeline.tracks[0]);
        Arc::make_mut(&mut track.clips[0]).transform.opacity = Animated::Static(0.4);
        Arc::make_mut(&mut track.clips[1]).transform.opacity = Animated::Static(0.8);
    }
    let mut app = test_app_with_project(project)?;
    let opacity = |app: &App, id: &str| {
        app.snapshot()
            .project()
            .find_clip(&ClipId::from(id))
            .map(|(_, _, clip)| clip.transform.opacity.clone())
    };
    // Start a keyboard/inspector series on the paste target.
    let _ = app.update(Message::Property(Box::new(PropertyChange::Opacity {
        clip_id: ClipId::from("b"),
        value: 0.6,
    })));
    assert_eq!(app.engine.undo_depth(), 1);
    app.selected_clips = BTreeSet::from([ClipId::from("a")]);
    app.selection_anchor = Some(ClipId::from("a"));
    assert!(app.copy_clip_attributes());
    app.selected_clips = BTreeSet::from([ClipId::from("b")]);
    app.selection_anchor = Some(ClipId::from("b"));
    // Only opacity differs between a and b, so Paste Attributes is a single SetProperty.
    assert!(app.paste_clip_attributes());
    assert_eq!(app.engine.undo_depth(), 2);
    assert_eq!(app.engine.undo_label(), Some("Paste attributes"));
    assert_eq!(opacity(&app, "b"), Some(Animated::Static(0.4)));
    // A following property edit must not merge into the paste gesture either.
    let _ = app.update(Message::Property(Box::new(PropertyChange::Opacity {
        clip_id: ClipId::from("b"),
        value: 0.2,
    })));
    assert_eq!(app.engine.undo_depth(), 3);
    app.undo()?;
    assert_eq!(opacity(&app, "b"), Some(Animated::Static(0.4)));
    app.undo()?;
    assert_eq!(opacity(&app, "b"), Some(Animated::Static(0.6)));
    app.undo()?;
    assert_eq!(opacity(&app, "b"), Some(Animated::Static(0.8)));
    Ok(())
}
#[test]
fn compact_36px_header_fits_and_headers_share_geometry_beyond_32_tracks()
-> Result<(), Box<dyn std::error::Error>> {
    use iced::advanced::layout;
    use iced::advanced::widget::Tree;
    ensure_test_fonts();
    let renderer = test_renderer()?;
    let mut project = Project::new(CanvasSettings::default());
    for index in 0..40 {
        let clip_id = format!("clip-{index}");
        push_text_track(
            &mut project,
            &format!("track-{index}"),
            &[(clip_id.as_str(), 0, 1_000_000)],
        );
    }
    let mut app = test_app_with_project(project)?;
    assert!(app.set_track_height(TrackId::from("track-39"), 36.0));
    assert!(app.set_track_height(TrackId::from("track-0"), 84.0));
    let viewport = app.timeline_viewport(800.0);
    let geometry = crate::timeline::TrackLayout::new(&viewport, 1.0);
    assert_eq!(geometry.track_height_at(39), 36.0);
    assert_eq!(geometry.track_height_at(0), 84.0);
    let expected_top = 22.0 + 36.0 + 38.0 * 56.0;
    assert!((geometry.track_top(0) - expected_top).abs() < 0.01);

    let mut element = app.headers();
    let mut tree = Tree::new(&element);
    let size = iced::Size::new(206.0, 3_000.0);
    let node = element.as_widget_mut().layout(
        &mut tree,
        &renderer,
        &layout::Limits::new(iced::Size::ZERO, size),
    );
    let mut probe = TextProbe::default();
    element
        .as_widget_mut()
        .operate(&mut tree, layout::Layout::new(&node), &renderer, &mut probe);
    let labels: Vec<&str> = probe.texts.iter().map(|(text, _)| text.as_str()).collect();
    assert!(
        labels.contains(&"T40"),
        "40th track header not rendered: {labels:?}"
    );
    let row0_texts: Vec<_> = probe
        .texts
        .iter()
        .filter(|(_, bounds)| bounds.y < 36.5)
        .collect();
    assert!(!row0_texts.is_empty());
    for (text, bounds) in &probe.texts {
        assert!(
            bounds.y >= -0.5,
            "header text {text} clipped above: {bounds:?}"
        );
    }
    for (text, bounds) in row0_texts {
        assert!(
            bounds.y + bounds.height <= 36.5,
            "compact 36px header text {text} clipped: {bounds:?}"
        );
    }
    let header_last_top = expected_top - crate::timeline::RULER_HEIGHT;
    let last_text = probe
        .texts
        .iter()
        .find(|(text, _)| text == "T1")
        .ok_or("T1 text")?;
    assert!(
        last_text.1.y >= header_last_top - 0.5,
        "T1 at {:?} expected >= {header_last_top}",
        last_text.1
    );
    assert!(last_text.1.y + last_text.1.height <= header_last_top + 84.5);
    Ok(())
}
#[test]
fn ui_group_move_adjacent_clips_reverse_ids_across_tracks_and_undo()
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
        &[("z", 1_000_000, 1_000_000), ("a", 2_000_000, 1_000_000)],
    );
    push_text_track(&mut project, "t2", &[]);
    push_text_track(&mut project, "t3", &[]);
    let mut app = test_app_with_project(project)?;
    app.selected_clips = BTreeSet::from([ClipId::from("a"), ClipId::from("z")]);
    app.selection_anchor = Some(ClipId::from("z"));
    app.set_timeline_tool(TimelineTool::Move);
    let cache = canvas::Cache::new();
    let bounds = widget_bounds();
    let viewport = app.timeline_view().viewport(bounds.width);
    let x_at = |time_us: TimeUs| bounds.x + viewport.time_to_x(time_us);
    let geometry = crate::timeline::TrackLayout::new(&app.timeline_viewport(bounds.width), 1.);
    let y_track = |index: usize| bounds.y + geometry.track_top(index) + 50.;
    let track_starts = |app: &App, track: &str| -> Vec<(String, TimeUs)> {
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
    };
    // Move +0.5s with reverse timeline ID order in the selection (a sorts before z).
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
    // Move back left by 0.5s.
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

    // V1 -> V2.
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
    // V2 -> V3.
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
    // V3 -> V2 back.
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
    // Undo all three track moves back to V1.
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
fn paste_attributes_adapts_animated_effects_and_masks_to_short_target()
-> Result<(), Box<dyn std::error::Error>> {
    use kerframe_core::{Animated, Effect, EffectId, EffectKind, Keyframe, Mask, MaskKind, Vec2};
    let mut project = project_with_clips(
        Rational::new(30, 1),
        &[("source", 0, 4_000_000), ("short", 5_000_000, 1_000_000)],
    );
    let source_effect = {
        let mut effect = Effect::new(
            EffectId::from("blur"),
            EffectKind::DualKawaseBlur {
                radius: Animated::Keyframed(vec![
                    Keyframe::new(0, 10.0, Default::default()),
                    Keyframe::new(2_000_000, 100.0, Default::default()),
                    Keyframe::new(4_000_000, 200.0, Default::default()),
                ]),
            },
        );
        effect.mask = Some(Mask {
            kind: MaskKind::Ellipse,
            center: Animated::Keyframed(vec![
                Keyframe::new(0, Vec2::new(0.0, 0.0), Default::default()),
                Keyframe::new(2_000_000, Vec2::new(0.5, -0.5), Default::default()),
                Keyframe::new(4_000_000, Vec2::new(-0.5, 0.5), Default::default()),
            ]),
            size: Animated::Keyframed(vec![
                Keyframe::new(0, Vec2::new(0.5, 0.5), Default::default()),
                Keyframe::new(2_000_000, Vec2::new(1.0, 1.0), Default::default()),
            ]),
            rotation_deg: Animated::Keyframed(vec![
                Keyframe::new(0, 0.0, Default::default()),
                Keyframe::new(2_000_000, 90.0, Default::default()),
            ]),
            feather: Animated::Keyframed(vec![
                Keyframe::new(0, 0.0, Default::default()),
                Keyframe::new(2_000_000, 1.0, Default::default()),
            ]),
            invert: true,
        });
        effect
    };
    Arc::make_mut(&mut project.timeline.tracks[0]).clips[0] = Arc::new(Clip {
        effects: vec![source_effect.clone()],
        ..(*Arc::make_mut(&mut project.timeline.tracks[0]).clips[0]).clone()
    });
    let mut app = test_app_with_project(project)?;
    app.selected_clips = BTreeSet::from([ClipId::from("source")]);
    app.selection_anchor = Some(ClipId::from("source"));
    assert!(app.copy_clip_attributes());
    app.selected_clips = BTreeSet::from([ClipId::from("short")]);
    app.selection_anchor = Some(ClipId::from("short"));
    assert!(app.paste_clip_attributes());
    assert_eq!(app.engine.undo_depth(), 1);
    assert_eq!(app.engine.undo_label(), Some("Paste attributes"));
    let snapshot = app.snapshot();
    let short = snapshot
        .project()
        .find_clip(&ClipId::from("short"))
        .ok_or("short target")?
        .2;
    assert_eq!(short.effects.len(), 1);
    let expected = source_effect.trimmed_to_duration(1_000_000);
    assert_eq!(short.effects[0].kind, expected.kind);
    assert_eq!(short.effects[0].mask, expected.mask);
    assert_ne!(short.effects[0].id, source_effect.id);
    let radius = match &short.effects[0].kind {
        EffectKind::DualKawaseBlur { radius } => radius.clone(),
        other => panic!("unexpected effect {other:?}"),
    };
    let Animated::Keyframed(keys) = radius else {
        panic!("expected trimmed keyframes");
    };
    assert_eq!(keys.len(), 2);
    assert_eq!(keys[0].time_us, 0);
    assert_eq!(keys[1].time_us, 1_000_000);
    assert!((keys[1].value - 55.0).abs() < 1e-4);
    let mask = short.effects[0].mask.as_ref().ok_or("trimmed mask")?;
    let Animated::Keyframed(rotation) = &mask.rotation_deg else {
        panic!("expected mask rotation keys");
    };
    assert_eq!(rotation.last().map(|key| key.time_us), Some(1_000_000));
    assert!((rotation[1].value - 45.0).abs() < 1e-4);
    app.undo()?;
    let snapshot = app.snapshot();
    let short = snapshot
        .project()
        .find_clip(&ClipId::from("short"))
        .ok_or("short after undo")?
        .2;
    assert!(short.effects.is_empty());
    Ok(())
}

#[test]
fn paste_attributes_mixed_selection_applies_visual_to_visual_and_audio_to_audio_only()
-> Result<(), Box<dyn std::error::Error>> {
    use kerframe_core::{
        Animated, Asset, AssetId, AssetKind, AssetMetadata, AudioChannelMode, AudioStreamInfo,
        Effect, EffectId, EffectKind,
    };
    let asset_id = AssetId::from("av");
    let mut project = Project::new(CanvasSettings {
        fps: Rational::new(30, 1),
        ..CanvasSettings::default()
    });
    project.insert_asset(Asset::new(
        asset_id.clone(),
        AssetKind::Video,
        "av.mp4",
        "",
        AssetMetadata {
            duration_us: 10_000_000,
            width: 640,
            height: 360,
            audio_streams: vec![AudioStreamInfo {
                stream_index: 0,
                codec: "aac".into(),
                sample_rate: 48_000,
                channels: 2,
                language: None,
            }],
            ..AssetMetadata::default()
        },
    ));
    let mut source_track = Track::new(TrackId::from("tv1"), TrackKind::Video, "V1");
    let mut source = Clip::new_media(ClipId::from("src"), asset_id.clone(), 0, 0, 2_000_000);
    source.transform.opacity = Animated::Static(0.4);
    source.transform.scale = Animated::Static(1.5);
    source.video_fade_in_us = 100_000;
    source.effects.push(Effect::new(
        EffectId::from("grade"),
        EffectKind::color_grade(),
    ));
    source.audio.volume = Animated::Static(0.5);
    source.audio.pan = 0.2;
    source.audio.fade_in_us = 100_000;
    source.audio.fade_out_us = 200_000;
    source.audio.channel_mode = AudioChannelMode::MonoMix;
    source
        .audio
        .effects
        .push(kerframe_core::AudioEffect::Eq3Band {
            low_db: 1.0,
            mid_db: 2.0,
            high_db: 3.0,
        });
    source_track.push_clip(source);
    project.push_track(source_track);
    let mut visual_track = Track::new(TrackId::from("tv2"), TrackKind::Video, "V2");
    visual_track.push_clip(Clip::new_media(
        ClipId::from("vtarget"),
        asset_id.clone(),
        0,
        0,
        2_000_000,
    ));
    project.push_track(visual_track);
    let mut audio_track = Track::new(TrackId::from("ta1"), TrackKind::Audio, "A1");
    let mut atarget = Clip::new_media(ClipId::from("atarget"), asset_id, 0, 0, 2_000_000);
    atarget.audio.volume = Animated::Static(0.8);
    atarget.audio.pan = -0.35;
    atarget.audio.fade_in_us = 50_000;
    atarget.audio.fade_out_us = 75_000;
    atarget.audio.channel_mode = AudioChannelMode::RightOnly;
    atarget
        .audio
        .effects
        .push(kerframe_core::AudioEffect::Eq3Band {
            low_db: -4.0,
            mid_db: -1.0,
            high_db: 2.0,
        });
    audio_track.push_clip(atarget);
    project.push_track(audio_track);

    let mut app = test_app_with_project(project)?;
    app.selected_clips = BTreeSet::from([ClipId::from("src")]);
    app.selection_anchor = Some(ClipId::from("src"));
    assert!(app.copy_clip_attributes());
    app.selected_clips = BTreeSet::from([ClipId::from("vtarget"), ClipId::from("atarget")]);
    app.selection_anchor = Some(ClipId::from("vtarget"));
    assert!(app.paste_clip_attributes());
    assert_eq!(app.engine.undo_depth(), 1);
    let snapshot = app.snapshot();
    let vtarget = snapshot
        .project()
        .find_clip(&ClipId::from("vtarget"))
        .ok_or("vtarget")?
        .2;
    assert_eq!(vtarget.transform.opacity, Animated::Static(0.4));
    assert_eq!(vtarget.transform.scale, Animated::Static(1.5));
    assert_eq!(vtarget.video_fade_in_us, 100_000);
    assert_eq!(vtarget.effects.len(), 1);
    assert_eq!(vtarget.audio.volume, Animated::Static(1.0));
    assert_eq!(vtarget.audio.pan, 0.0);
    assert_eq!(vtarget.audio.channel_mode, AudioChannelMode::Stereo);
    assert!(vtarget.audio.effects.is_empty());
    let atarget = snapshot
        .project()
        .find_clip(&ClipId::from("atarget"))
        .ok_or("atarget")?
        .2;
    assert_eq!(atarget.transform.opacity, Animated::Static(1.0));
    assert_eq!(atarget.transform.scale, Animated::Static(1.0));
    assert_eq!(atarget.video_fade_in_us, 0);
    assert!(atarget.effects.is_empty());
    // A Video-track source must not carry audio attributes onto the selected Audio clip
    // of the same A/V pair; the target keeps its own audio settings.
    assert_eq!(atarget.audio.volume, Animated::Static(0.8));
    assert_eq!(atarget.audio.pan, -0.35);
    assert_eq!(
        (atarget.audio.fade_in_us, atarget.audio.fade_out_us),
        (50_000, 75_000)
    );
    assert_eq!(atarget.audio.channel_mode, AudioChannelMode::RightOnly);
    assert_eq!(
        atarget.audio.effects,
        vec![kerframe_core::AudioEffect::Eq3Band {
            low_db: -4.0,
            mid_db: -1.0,
            high_db: 2.0,
        }]
    );
    app.undo()?;
    let snapshot = app.snapshot();
    assert_eq!(
        snapshot
            .project()
            .find_clip(&ClipId::from("vtarget"))
            .ok_or("vtarget undo")?
            .2
            .transform
            .opacity,
        Animated::Static(1.0)
    );
    assert_eq!(
        snapshot
            .project()
            .find_clip(&ClipId::from("atarget"))
            .ok_or("atarget undo")?
            .2
            .audio
            .volume,
        Animated::Static(0.8)
    );
    Ok(())
}

#[test]
fn paste_attributes_skips_incompatible_pitch_preserved_for_reverse_freeze_and_speed()
-> Result<(), Box<dyn std::error::Error>> {
    use kerframe_core::{
        Animated, Asset, AssetId, AssetKind, AssetMetadata, AudioStreamInfo, AudioTimeStretch,
        TimeRemap,
    };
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
    let mut source = Clip::new_media(ClipId::from("pitch"), asset_id.clone(), 0, 0, 2_000_000);
    source.time_remap = TimeRemap::Constant {
        speed: 2.0,
        reverse: false,
    };
    source.source_in = 0;
    source.audio.time_stretch = AudioTimeStretch::PitchPreserved;
    source.audio.volume = Animated::Static(0.7);
    track.push_clip(source);
    for (id, start, time_remap) in [
        (
            "reverse",
            3_000_000,
            TimeRemap::Constant {
                speed: 2.0,
                reverse: true,
            },
        ),
        (
            "freeze",
            6_000_000,
            TimeRemap::FreezeFrame {
                source_time_us: 1_000_000,
            },
        ),
        (
            "fast",
            9_000_000,
            TimeRemap::Constant {
                speed: 10.0,
                reverse: false,
            },
        ),
    ] {
        let mut target = Clip::new_media(ClipId::from(id), asset_id.clone(), start, 0, 1_000_000);
        target.time_remap = time_remap;
        assert_eq!(target.audio.time_stretch, AudioTimeStretch::Varispeed);
        track.push_clip(target);
    }
    project.push_track(track);
    let mut app = test_app_with_project(project)?;
    app.selected_clips = BTreeSet::from([ClipId::from("pitch")]);
    app.selection_anchor = Some(ClipId::from("pitch"));
    assert!(app.copy_clip_attributes());
    app.selected_clips = BTreeSet::from([
        ClipId::from("reverse"),
        ClipId::from("freeze"),
        ClipId::from("fast"),
    ]);
    app.selection_anchor = Some(ClipId::from("reverse"));
    assert!(app.paste_clip_attributes());
    assert_eq!(app.engine.undo_depth(), 1);
    let snapshot = app.snapshot();
    for id in ["reverse", "freeze", "fast"] {
        let clip = snapshot
            .project()
            .find_clip(&ClipId::from(id))
            .ok_or("target clip")?
            .2;
        assert_eq!(clip.audio.volume, Animated::Static(0.7));
        assert_eq!(clip.audio.time_stretch, AudioTimeStretch::Varispeed);
    }
    app.undo()?;
    let snapshot = app.snapshot();
    for id in ["reverse", "freeze", "fast"] {
        let clip = snapshot
            .project()
            .find_clip(&ClipId::from(id))
            .ok_or("target undo clip")?
            .2;
        assert_eq!(clip.audio.volume, Animated::Static(1.0));
    }
    Ok(())
}

#[test]
fn paste_attributes_audio_source_to_audio_target_copies_audio_only()
-> Result<(), Box<dyn std::error::Error>> {
    use kerframe_core::{
        Animated, Asset, AssetId, AssetKind, AssetMetadata, AudioChannelMode, AudioEffect,
        AudioStreamInfo,
    };
    let asset_id = AssetId::from("av");
    let mut project = Project::new(CanvasSettings {
        fps: Rational::new(30, 1),
        ..CanvasSettings::default()
    });
    project.insert_asset(Asset::new(
        asset_id.clone(),
        AssetKind::Video,
        "av.mp4",
        "",
        AssetMetadata {
            duration_us: 10_000_000,
            width: 640,
            height: 360,
            audio_streams: vec![AudioStreamInfo {
                stream_index: 0,
                codec: "aac".into(),
                sample_rate: 48_000,
                channels: 2,
                language: None,
            }],
            ..AssetMetadata::default()
        },
    ));
    let mut audio_track = Track::new(TrackId::from("audio"), TrackKind::Audio, "A1");
    let mut source = Clip::new_media(ClipId::from("asrc"), asset_id.clone(), 0, 0, 2_000_000);
    source.audio.volume = Animated::Static(0.6);
    source.audio.pan = -0.3;
    source.audio.fade_in_us = 120_000;
    source.audio.fade_out_us = 180_000;
    source.audio.channel_mode = AudioChannelMode::LeftOnly;
    source.audio.effects.push(AudioEffect::Eq3Band {
        low_db: -2.0,
        mid_db: 1.5,
        high_db: 4.0,
    });
    audio_track.push_clip(source);
    audio_track.push_clip(Clip::new_media(
        ClipId::from("atarget"),
        asset_id.clone(),
        3_000_000,
        0,
        2_000_000,
    ));
    project.push_track(audio_track);
    let mut video_track = Track::new(TrackId::from("video"), TrackKind::Video, "V1");
    let mut vtarget = Clip::new_media(ClipId::from("vtarget"), asset_id, 0, 0, 2_000_000);
    vtarget.transform.opacity = Animated::Static(1.0);
    video_track.push_clip(vtarget);
    project.push_track(video_track);

    let mut app = test_app_with_project(project)?;
    app.selected_clips = BTreeSet::from([ClipId::from("asrc")]);
    app.selection_anchor = Some(ClipId::from("asrc"));
    assert!(app.copy_clip_attributes());
    app.selected_clips = BTreeSet::from([ClipId::from("atarget"), ClipId::from("vtarget")]);
    app.selection_anchor = Some(ClipId::from("atarget"));
    assert!(app.paste_clip_attributes());
    assert_eq!(app.engine.undo_depth(), 1);
    let snapshot = app.snapshot();
    let atarget = snapshot
        .project()
        .find_clip(&ClipId::from("atarget"))
        .ok_or("atarget")?
        .2;
    assert_eq!(atarget.audio.volume, Animated::Static(0.6));
    assert_eq!(atarget.audio.pan, -0.3);
    assert_eq!(
        (atarget.audio.fade_in_us, atarget.audio.fade_out_us),
        (120_000, 180_000)
    );
    assert_eq!(atarget.audio.channel_mode, AudioChannelMode::LeftOnly);
    assert_eq!(atarget.audio.effects.len(), 1);
    assert_eq!(atarget.transform.opacity, Animated::Static(1.0));
    assert!(atarget.effects.is_empty());
    let vtarget = snapshot
        .project()
        .find_clip(&ClipId::from("vtarget"))
        .ok_or("vtarget")?
        .2;
    assert_eq!(vtarget.audio.volume, Animated::Static(1.0));
    assert_eq!(vtarget.audio.pan, 0.0);
    assert!(vtarget.audio.effects.is_empty());
    app.undo()?;
    let snapshot = app.snapshot();
    let atarget = snapshot
        .project()
        .find_clip(&ClipId::from("atarget"))
        .ok_or("atarget undo")?
        .2;
    assert_eq!(atarget.audio.volume, Animated::Static(1.0));
    Ok(())
}

#[test]
fn fade_handle_regrab_uses_delta_keeps_tooltip_preview_and_cancels_cleanly()
-> Result<(), Box<dyn std::error::Error>> {
    let mut project = project_with_clips(Rational::new(30, 1), &[("a", 1_000_000, 2_000_000)]);
    {
        let track = Arc::make_mut(&mut project.timeline.tracks[0]);
        Arc::make_mut(&mut track.clips[0]).video_fade_in_us = 500_000;
    }
    let mut app = test_app_with_project(project)?;
    let cache = canvas::Cache::new();
    let bounds = widget_bounds();
    let viewport = app.timeline_view().viewport(bounds.width);
    let program = timeline_program(&app, &cache);
    let mut state = TimelineState::default();
    let start = Point::new(bounds.x + viewport.time_to_x(1_500_000), bounds.y + 28.0);
    seed_timeline_geometry(&program, &mut state, bounds, start);
    let _ = timeline_press(&program, &mut state, bounds, start).ok_or("fade press")?;
    assert_eq!(
        app.active_interactive_edit().map(|edit| edit.kind),
        Some(InteractiveEditKind::FadeDrag)
    );
    let moved = Point::new(bounds.x + viewport.time_to_x(1_700_000), bounds.y + 28.0);
    let _ = timeline_mouse_update(&program, &mut state, &move_drag_event(moved), bounds, moved)
        .ok_or("fade move")?;
    let _ = timeline_redraw(&program, &mut state, bounds, moved);
    assert_eq!(
        app.preview_override()
            .and_then(|preview| preview.video_fade),
        Some((kerframe_core::TrimEdge::Start, 700_000)),
        "re-grab must add drag delta to the existing fade"
    );
    // Return the pointer to the original position: tooltip/preview stay active, no commit.
    let _ = timeline_mouse_update(&program, &mut state, &move_drag_event(start), bounds, start)
        .ok_or("fade return move")?;
    let _ = timeline_redraw(&program, &mut state, bounds, start);
    {
        let snapshot = app.snapshot();
        assert_eq!(
            snapshot.project().timeline.tracks[0].clips[0].video_fade_in_us,
            500_000
        );
    }
    assert_eq!(
        app.preview_override()
            .and_then(|preview| preview.video_fade),
        Some((kerframe_core::TrimEdge::Start, 500_000))
    );
    let (message, _) = timeline_mouse_update(
        &program,
        &mut state,
        &canvas::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
        bounds,
        start,
    )
    .ok_or("fade return release")?;
    assert!(message.is_none(), "returning to original must not commit");
    assert!(app.preview_override().is_none());
    assert_eq!(app.engine.undo_depth(), 0);
    // A fresh gesture commits once and undo restores the pre-gesture fade.
    let program = timeline_program(&app, &cache);
    let mut state = TimelineState::default();
    let _ = timeline_press(&program, &mut state, bounds, start).ok_or("second press")?;
    let moved = Point::new(bounds.x + viewport.time_to_x(1_800_000), bounds.y + 28.0);
    let _ = timeline_mouse_update(&program, &mut state, &move_drag_event(moved), bounds, moved)
        .ok_or("second move")?;
    let _ = timeline_redraw(&program, &mut state, bounds, moved);
    let (message, _) = timeline_mouse_update(
        &program,
        &mut state,
        &canvas::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
        bounds,
        moved,
    )
    .ok_or("second release")?;
    let Some(Message::Edit(_, _, command)) = message else {
        panic!("expected second fade commit, got {message:?}");
    };
    let _ = app.update(Message::Edit(
        app.snapshot().identity(),
        app.snapshot().revision(),
        command,
    ));
    assert_eq!(app.engine.undo_depth(), 1);
    {
        let snapshot = app.snapshot();
        assert_eq!(
            snapshot.project().timeline.tracks[0].clips[0].video_fade_in_us,
            800_000
        );
    }
    app.undo()?;
    let snapshot = app.snapshot();
    assert_eq!(
        snapshot.project().timeline.tracks[0].clips[0].video_fade_in_us,
        500_000
    );
    // Escape cancels a live fade drag without committing or leaving an override.
    let program = timeline_program(&app, &cache);
    let mut state = TimelineState::default();
    let _ = timeline_press(&program, &mut state, bounds, start).ok_or("escape press")?;
    let moved = Point::new(bounds.x + viewport.time_to_x(1_900_000), bounds.y + 28.0);
    let _ = timeline_mouse_update(&program, &mut state, &move_drag_event(moved), bounds, moved)
        .ok_or("escape move")?;
    let _ = timeline_redraw(&program, &mut state, bounds, moved);
    assert!(app.preview_override().is_some());
    let escape = canvas::Event::Keyboard(iced::keyboard::Event::KeyPressed {
        key: iced::keyboard::Key::Named(iced::keyboard::key::Named::Escape),
        modified_key: iced::keyboard::Key::Named(iced::keyboard::key::Named::Escape),
        physical_key: iced::keyboard::key::Physical::Code(iced::keyboard::key::Code::Escape),
        location: iced::keyboard::Location::Standard,
        modifiers: iced::keyboard::Modifiers::NONE,
        text: None,
        repeat: false,
    });
    let (message, _) = timeline_mouse_update(&program, &mut state, &escape, bounds, moved)
        .ok_or("escape cancel")?;
    assert!(message.is_none());
    assert!(app.preview_override().is_none());
    assert_eq!(app.engine.undo_depth(), 0);
    Ok(())
}

#[test]
fn paste_attributes_adapts_animations_and_repeated_paste_is_noop()
-> Result<(), Box<dyn std::error::Error>> {
    use kerframe_core::{
        Animated, Asset, AssetId, AssetKind, AssetMetadata, AudioEffect, AudioStreamInfo, Effect,
        EffectId, EffectKind, Keyframe, Vec2,
    };
    let video_asset = AssetId::from("video");
    let audio_asset = AssetId::from("audio");
    let mut project = Project::new(CanvasSettings {
        fps: Rational::new(30, 1),
        ..CanvasSettings::default()
    });
    project.insert_asset(Asset::new(
        video_asset.clone(),
        AssetKind::Video,
        "video.mp4",
        "",
        AssetMetadata {
            duration_us: 10_000_000,
            width: 640,
            height: 360,
            ..AssetMetadata::default()
        },
    ));
    project.insert_asset(Asset::new(
        audio_asset.clone(),
        AssetKind::Audio,
        "audio.wav",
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

    let source_effect = Effect::new(
        EffectId::from("blur"),
        EffectKind::DualKawaseBlur {
            radius: Animated::Keyframed(vec![
                Keyframe::new(0, 10.0, Default::default()),
                Keyframe::new(2_000_000, 50.0, Default::default()),
            ]),
        },
    );
    let mut video_track = Track::new(TrackId::from("tv"), TrackKind::Video, "V1");
    let mut vsource = Clip::new_media(
        ClipId::from("vsource"),
        video_asset.clone(),
        0,
        0,
        4_000_000,
    );
    vsource.transform.opacity = Animated::Keyframed(vec![
        Keyframe::new(0, 0.0, Default::default()),
        Keyframe::new(2_000_000, 1.0, Default::default()),
    ]);
    vsource.transform.position = Animated::Keyframed(vec![
        Keyframe::new(0, Vec2::ZERO, Default::default()),
        Keyframe::new(2_000_000, Vec2::new(2.0, -2.0), Default::default()),
    ]);
    vsource.layer_params.corner_radius = Animated::Keyframed(vec![
        Keyframe::new(0, 0.0, Default::default()),
        Keyframe::new(2_000_000, 0.5, Default::default()),
    ]);
    vsource.layer_params.border_width = Animated::Keyframed(vec![
        Keyframe::new(0, 0.0, Default::default()),
        Keyframe::new(2_000_000, 0.4, Default::default()),
    ]);
    vsource.effects.push(source_effect.clone());
    video_track.push_clip(vsource);
    video_track.push_clip(Clip::new_media(
        ClipId::from("vshort"),
        video_asset,
        5_000_000,
        0,
        1_000_000,
    ));
    project.push_track(video_track);

    let mut audio_track = Track::new(TrackId::from("ta"), TrackKind::Audio, "A1");
    let mut asource = Clip::new_media(
        ClipId::from("asource"),
        audio_asset.clone(),
        0,
        0,
        4_000_000,
    );
    asource.audio.volume = Animated::Keyframed(vec![
        Keyframe::new(0, 0.0, Default::default()),
        Keyframe::new(2_000_000, 1.0, Default::default()),
    ]);
    asource.audio.effects.push(AudioEffect::Eq3Band {
        low_db: 1.0,
        mid_db: 2.0,
        high_db: 3.0,
    });
    audio_track.push_clip(asource);
    audio_track.push_clip(Clip::new_media(
        ClipId::from("ashort"),
        audio_asset,
        5_000_000,
        0,
        1_000_000,
    ));
    project.push_track(audio_track);

    let mut app = test_app_with_project(project)?;

    // Scalar, vector and effect animations are trimmed with the core TrimClip end rules.
    app.selected_clips = BTreeSet::from([ClipId::from("vsource")]);
    app.selection_anchor = Some(ClipId::from("vsource"));
    assert!(app.copy_clip_attributes());
    app.selected_clips = BTreeSet::from([ClipId::from("vshort")]);
    app.selection_anchor = Some(ClipId::from("vshort"));
    assert!(app.paste_clip_attributes());
    assert_eq!(app.engine.undo_depth(), 1);
    assert_eq!(app.engine.undo_label(), Some("Paste attributes"));
    let expected_effect = source_effect.trimmed_to_duration(1_000_000);
    let pasted_effect_id = {
        let snapshot = app.snapshot();
        let clip = snapshot
            .project()
            .find_clip(&ClipId::from("vshort"))
            .ok_or("vshort")?
            .2;
        let Animated::Keyframed(opacity) = &clip.transform.opacity else {
            panic!("expected trimmed opacity keyframes");
        };
        assert_eq!(opacity.len(), 2);
        assert_eq!(opacity[0].time_us, 0);
        assert_eq!(opacity[1].time_us, 1_000_000);
        assert!((opacity[0].value - 0.0).abs() < 1e-6);
        assert!((opacity[1].value - 0.5).abs() < 1e-6);
        let Animated::Keyframed(position) = &clip.transform.position else {
            panic!("expected trimmed position keyframes");
        };
        assert_eq!(position.len(), 2);
        assert_eq!(position[1].time_us, 1_000_000);
        assert!((position[1].value.x - 1.0).abs() < 1e-6);
        assert!((position[1].value.y + 1.0).abs() < 1e-6);
        let Animated::Keyframed(corner) = &clip.layer_params.corner_radius else {
            panic!("expected trimmed corner radius keyframes");
        };
        assert_eq!(corner.len(), 2);
        assert_eq!(corner[1].time_us, 1_000_000);
        assert!((corner[1].value - 0.25).abs() < 1e-6);
        let Animated::Keyframed(border) = &clip.layer_params.border_width else {
            panic!("expected trimmed border width keyframes");
        };
        assert_eq!(border.len(), 2);
        assert_eq!(border[1].time_us, 1_000_000);
        assert!((border[1].value - 0.2).abs() < 1e-6);
        assert_eq!(clip.effects.len(), 1);
        assert_eq!(clip.effects[0].kind, expected_effect.kind);
        assert_ne!(clip.effects[0].id, source_effect.id);
        clip.effects[0].id.clone()
    };
    let revision = app.snapshot().revision();
    let before = app.snapshot().project().clone();
    assert!(
        !app.paste_clip_attributes(),
        "repeated paste of adapted attributes must be a no-op"
    );
    assert_eq!(app.snapshot().revision(), revision);
    assert_eq!(app.engine.undo_depth(), 1);
    assert_eq!(app.snapshot().project(), &before);
    assert_eq!(
        app.snapshot()
            .project()
            .find_clip(&ClipId::from("vshort"))
            .ok_or("vshort after repeat")?
            .2
            .effects[0]
            .id,
        pasted_effect_id
    );
    app.undo()?;
    assert_eq!(app.engine.undo_depth(), 0);
    let snapshot = app.snapshot();
    let clip = snapshot
        .project()
        .find_clip(&ClipId::from("vshort"))
        .ok_or("vshort after undo")?
        .2;
    assert_eq!(clip.transform.opacity, Animated::Static(1.0));
    assert_eq!(clip.transform.position, Animated::Static(Vec2::ZERO));
    assert_eq!(clip.layer_params.corner_radius, Animated::Static(0.0));
    assert_eq!(clip.layer_params.border_width, Animated::Static(0.0));
    assert!(clip.effects.is_empty());

    // Audio volume uses the same trim-end adaptation and repeated-paste no-op contract.
    app.selected_clips = BTreeSet::from([ClipId::from("asource")]);
    app.selection_anchor = Some(ClipId::from("asource"));
    assert!(app.copy_clip_attributes());
    app.selected_clips = BTreeSet::from([ClipId::from("ashort")]);
    app.selection_anchor = Some(ClipId::from("ashort"));
    assert!(app.paste_clip_attributes());
    assert_eq!(app.engine.undo_depth(), 1);
    {
        let snapshot = app.snapshot();
        let clip = snapshot
            .project()
            .find_clip(&ClipId::from("ashort"))
            .ok_or("ashort")?
            .2;
        let Animated::Keyframed(volume) = &clip.audio.volume else {
            panic!("expected trimmed volume keyframes");
        };
        assert_eq!(volume.len(), 2);
        assert_eq!(volume[0].time_us, 0);
        assert_eq!(volume[1].time_us, 1_000_000);
        assert!((volume[0].value - 0.0).abs() < 1e-6);
        assert!((volume[1].value - 0.5).abs() < 1e-6);
        assert_eq!(clip.audio.effects.len(), 1);
    }
    let revision = app.snapshot().revision();
    let before = app.snapshot().project().clone();
    assert!(!app.paste_clip_attributes());
    assert_eq!(app.snapshot().revision(), revision);
    assert_eq!(app.engine.undo_depth(), 1);
    assert_eq!(app.snapshot().project(), &before);
    app.undo()?;
    let snapshot = app.snapshot();
    let clip = snapshot
        .project()
        .find_clip(&ClipId::from("ashort"))
        .ok_or("ashort after undo")?
        .2;
    assert_eq!(clip.audio.volume, Animated::Static(1.0));
    assert!(clip.audio.effects.is_empty());
    Ok(())
}

#[test]
fn fade_handles_drag_to_zero_at_both_clip_boundaries_with_grab_offset_and_undo()
-> Result<(), Box<dyn std::error::Error>> {
    let mut project = project_with_clips(Rational::new(30, 1), &[("a", 1_000_000, 2_000_000)]);
    {
        let track = Arc::make_mut(&mut project.timeline.tracks[0]);
        let clip = Arc::make_mut(&mut track.clips[0]);
        clip.video_fade_in_us = 500_000;
        clip.video_fade_out_us = 400_000;
    }
    let mut app = test_app_with_project(project)?;
    let cache = canvas::Cache::new();
    let bounds = widget_bounds();
    let viewport = app.timeline_view().viewport(bounds.width);

    // Fade-in handle sits at the envelope end (clip start + 500 ms), not at the clip edge.
    let in_handle = Point::new(
        bounds.x + viewport.time_to_x(1_500_000) - 3.0,
        bounds.y + 28.0,
    );
    let program = timeline_program(&app, &cache);
    let mut state = TimelineState::default();
    seed_timeline_geometry(&program, &mut state, bounds, in_handle);
    let _ = timeline_press(&program, &mut state, bounds, in_handle).ok_or("in press")?;
    assert_eq!(
        app.active_interactive_edit().map(|edit| edit.kind),
        Some(InteractiveEditKind::FadeDrag)
    );
    let clip_start = Point::new(bounds.x + viewport.time_to_x(1_000_000), bounds.y + 28.0);
    let _ = timeline_mouse_update(
        &program,
        &mut state,
        &move_drag_event(clip_start),
        bounds,
        clip_start,
    )
    .ok_or("in move")?;
    let _ = timeline_redraw(&program, &mut state, bounds, clip_start);
    assert_eq!(
        app.preview_override()
            .and_then(|preview| preview.video_fade),
        Some((kerframe_core::TrimEdge::Start, 0))
    );
    let (message, _) = timeline_mouse_update(
        &program,
        &mut state,
        &canvas::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
        bounds,
        clip_start,
    )
    .ok_or("in release")?;
    let Some(Message::Edit(_, _, command)) = message else {
        panic!("expected fade-in commit, got {message:?}");
    };
    assert!(matches!(
        command.as_ref(),
        EditCommand::SetProperty {
            change: PropertyChange::VideoFade {
                edge: kerframe_core::TrimEdge::Start,
                duration_us: 0,
                ..
            }
        }
    ));
    let _ = app.update(Message::Edit(
        app.snapshot().identity(),
        app.snapshot().revision(),
        command,
    ));
    assert_eq!(app.engine.undo_depth(), 1);
    {
        let snapshot = app.snapshot();
        let clip = &snapshot.project().timeline.tracks[0].clips[0];
        assert_eq!(clip.video_fade_in_us, 0);
        assert_eq!(clip.video_fade_out_us, 400_000);
    }
    app.undo()?;
    assert_eq!(app.engine.undo_depth(), 0);
    {
        let snapshot = app.snapshot();
        let clip = &snapshot.project().timeline.tracks[0].clips[0];
        assert_eq!(clip.video_fade_in_us, 500_000);
        assert_eq!(clip.video_fade_out_us, 400_000);
    }

    // Fade-out handle sits at clip end - 400 ms; dragging to the right boundary clears it.
    let out_handle = Point::new(
        bounds.x + viewport.time_to_x(2_600_000) + 3.0,
        bounds.y + 28.0,
    );
    let program = timeline_program(&app, &cache);
    let mut state = TimelineState::default();
    seed_timeline_geometry(&program, &mut state, bounds, out_handle);
    let _ = timeline_press(&program, &mut state, bounds, out_handle).ok_or("out press")?;
    assert_eq!(
        app.active_interactive_edit().map(|edit| edit.kind),
        Some(InteractiveEditKind::FadeDrag)
    );
    let clip_end = Point::new(bounds.x + viewport.time_to_x(3_000_000), bounds.y + 28.0);
    let _ = timeline_mouse_update(
        &program,
        &mut state,
        &move_drag_event(clip_end),
        bounds,
        clip_end,
    )
    .ok_or("out move")?;
    let _ = timeline_redraw(&program, &mut state, bounds, clip_end);
    assert_eq!(
        app.preview_override()
            .and_then(|preview| preview.video_fade),
        Some((kerframe_core::TrimEdge::End, 0))
    );
    let (message, _) = timeline_mouse_update(
        &program,
        &mut state,
        &canvas::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
        bounds,
        clip_end,
    )
    .ok_or("out release")?;
    let Some(Message::Edit(_, _, command)) = message else {
        panic!("expected fade-out commit, got {message:?}");
    };
    let _ = app.update(Message::Edit(
        app.snapshot().identity(),
        app.snapshot().revision(),
        command,
    ));
    assert_eq!(app.engine.undo_depth(), 1);
    {
        let snapshot = app.snapshot();
        let clip = &snapshot.project().timeline.tracks[0].clips[0];
        assert_eq!(clip.video_fade_in_us, 500_000);
        assert_eq!(clip.video_fade_out_us, 0);
    }
    app.undo()?;
    let snapshot = app.snapshot();
    let clip = &snapshot.project().timeline.tracks[0].clips[0];
    assert_eq!(clip.video_fade_in_us, 500_000);
    assert_eq!(clip.video_fade_out_us, 400_000);
    assert_eq!(app.engine.undo_depth(), 0);
    Ok(())
}
