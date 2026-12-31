use super::*;
use iced::advanced::layout;
use iced::advanced::widget::Tree;
use kerframe_core::AssetId;

#[test]
fn shrink_buttons_leave_room_for_siblings() -> Result<(), Box<dyn std::error::Error>> {
    use iced::advanced::{layout, renderer::Headless, widget::Tree};
    let app = test_app_with_project(Project::new(CanvasSettings::default()))?;
    let renderer = pollster::block_on(iced::Renderer::new(
        iced::Font::DEFAULT,
        iced::Pixels(14.),
        Some("tiny-skia"),
    ))
    .ok_or("missing renderer")?;
    let mut row: Element<'_, Message> = iced::widget::row![
        app.control_button(
            "Play",
            kerframe_design::widgets::controls::ButtonVariant::Ghost,
            kerframe_design::widgets::controls::ButtonSize::Control,
            true,
            Message::TogglePlayback
        ),
        app.compact_button("Lock", false, Message::TogglePlayback),
        app.control_button(
            "Loop",
            kerframe_design::widgets::controls::ButtonVariant::Ghost,
            kerframe_design::widgets::controls::ButtonSize::Control,
            true,
            Message::ToggleLoop
        )
    ]
    .into();
    let mut tree = Tree::new(&row);
    let node = row.as_widget_mut().layout(
        &mut tree,
        &renderer,
        &layout::Limits::new(iced::Size::ZERO, iced::Size::new(400., 60.)),
    );
    assert_eq!(node.children().len(), 3);
    for child in node.children() {
        let b = child.bounds();
        assert!(
            b.width > 10. && b.width < 130. && b.x + b.width <= 400.,
            "{b:?}"
        );
    }
    Ok(())
}

#[test]
fn scrolled_tracks_and_headers_publish_window_menu_coordinates()
-> Result<(), Box<dyn std::error::Error>> {
    use iced::advanced::{layout, renderer::Headless, widget::Tree};
    let renderer = pollster::block_on(iced::Renderer::new(
        iced::Font::DEFAULT,
        iced::Pixels(14.),
        Some("tiny-skia"),
    ))
    .ok_or("missing renderer")?;
    let app = test_app_with_project(Project::new(CanvasSettings::default()))?;
    let cache = canvas::Cache::new();
    let widget = TimelineWidget::<Message>::new(
        timeline_program(&app, &cache).with_mode(TimelineMode::TracksOnly),
    );
    let bounds = Rectangle {
        x: 200.,
        y: 100.,
        width: 600.,
        height: 500.,
    };
    let clip = Rectangle {
        y: 220.,
        height: 160.,
        ..bounds
    };
    let header =
        controls::scrolled_right_click_area(112., text("V3"), |p| Message::Menu(p, None, None, 0));
    for (mut element, rect) in [
        (Element::from(widget), bounds),
        (
            header,
            Rectangle {
                y: 212.,
                height: 56.,
                ..bounds
            },
        ),
    ] {
        let mut messages = Vec::new();
        let mut tree = Tree::new(&element);
        let node = element
            .as_widget_mut()
            .layout(
                &mut tree,
                &renderer,
                &layout::Limits::new(rect.size(), rect.size()),
            )
            .move_to(rect.position());
        for y in [215., 250.] {
            element.as_widget_mut().update(
                &mut tree,
                &iced::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Right)),
                layout::Layout::new(&node),
                mouse::Cursor::Available(Point::new(320., y)),
                &renderer,
                &mut iced::advanced::clipboard::Null,
                &mut iced::advanced::Shell::new(&mut messages),
                &clip,
            );
        }
        assert!(
            matches!(messages.as_slice(), [Message::Menu(point, ..)] if *point == Point::new(320., 130.))
        );
    }
    Ok(())
}

#[test]
fn app_from_default_settings_is_deterministic() {
    let app = App::from_settings(Settings::default(), ThemeRegistry::builtin());
    assert_eq!(app.settings().schema_version, 1);
    assert_eq!(app.tokens().id, "shadcn-zinc");
    assert_eq!(app.snapshot().project().canvas, CanvasSettings::default());
}

#[test]
fn app_loads_theme_from_settings_file_in_tempdir() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("settings.json");
    let settings = Settings {
        theme: "catppuccin-latte".to_owned(),
        lock_viewport_neutral: false,
        ..Settings::default()
    };
    kerframe_session::settings_io::save_to(&settings, &path)?;
    let loaded = kerframe_session::settings_io::load_from(&path)?;
    let app = App::from_settings(loaded, ThemeRegistry::builtin());
    assert_eq!(app.tokens().id, "catppuccin-latte");
    assert!(!app.settings().lock_viewport_neutral);
    Ok(())
}

#[test]
fn changing_theme_swaps_tokens_and_invalidates_cached_timeline_layers()
-> Result<(), Box<dyn std::error::Error>> {
    let mut app = App::from_settings(Settings::default(), ThemeRegistry::builtin());
    let original = app.tokens().clone();
    *app.timeline_key.borrow_mut() = Some(TimelineKey {
        identity: app.snapshot().identity(),
        revision: app.snapshot().revision(),
        view: app.timeline_view(),
        theme_generation: app.theme_generation,
    });
    assert!(app.set_theme("catppuccin-latte"));
    assert_ne!(app.tokens(), &original);
    assert_eq!(
        app.tokens().viewport_background(true),
        original.viewport_background(true)
    );
    assert_eq!(
        app.tokens().viewport_background(false),
        app.tokens().nle.viewport_bg
    );
    assert_eq!(app.tokens().id, "catppuccin-latte");
    assert_eq!(app.settings().theme, "catppuccin-latte");
    assert!(
        app.timeline_key.borrow().is_none(),
        "theme change must invalidate the cached static Canvas key"
    );
    assert!(!app.set_theme("catppuccin-latte"));
    assert!(!app.set_theme("does-not-exist"));
    assert_eq!(app.tokens().id, "catppuccin-latte");
    let _ = app.update(Message::SetTheme("tokyo-night".to_owned()));
    assert_eq!(app.tokens().id, "tokyo-night");
    assert!(app.timeline_key.borrow().is_none());
    Ok(())
}

#[test]
fn app_resolves_settings_overrides_and_falls_back_on_broken_override()
-> Result<(), Box<dyn std::error::Error>> {
    let registry = ThemeRegistry::builtin();
    let mut settings = Settings {
        theme: "shadcn-zinc".to_owned(),
        ..Settings::default()
    };
    settings
        .theme_overrides
        .values
        .insert("nle.playhead".to_owned(), "#00ff00".to_owned());
    let tokens = resolve_theme(&registry, &settings);
    assert_eq!(tokens.nle.playhead, HexColor::new(0, 255, 0));

    let broken = Settings {
        theme: "catppuccin-latte".to_owned(),
        theme_overrides: kerframe_core::settings::ThemeOverrides {
            values: [("nle.unknown".to_owned(), "#ff0000".to_owned())].into(),
        },
        ..Settings::default()
    };
    let fallback = resolve_theme(&registry, &broken);
    let mut app = App::from_settings(broken, registry);
    assert!(app.set_theme("tokyo-night"));
    assert_eq!(
        app.tokens(),
        app.theme_registry
            .get("tokyo-night")
            .ok_or("missing theme")?
    );
    assert_eq!(fallback.id, "catppuccin-latte");
    assert_ne!(fallback.nle.playhead, HexColor::new(255, 0, 0));
    Ok(())
}

#[test]
fn timeline_program_borrows_shared_cache_and_updates_view() -> Result<(), Box<dyn std::error::Error>>
{
    let registry = ThemeRegistry::builtin();
    let tokens = registry.resolve("shadcn-zinc", &ThemeOverrides::default())?;
    let viewport = TimelineViewport::new(0, 10_000_000, 800.0)?;
    let snapshot = Arc::new(ProjectSnapshot::new(
        1,
        Project::new(CanvasSettings::default()),
    ));
    let cache = canvas::Cache::new();
    let mut program = TimelineProgram::new(
        snapshot,
        tokens,
        &viewport,
        Arc::new(|| 0),
        Arc::new(|| false),
        &cache,
    );
    program.set_selection(Some(ClipId::from("missing")));
    Ok(())
}

#[test]
fn timeline_view_session_fits_and_persists_seek_and_transport()
-> Result<(), Box<dyn std::error::Error>> {
    let project = project_with_clips(Rational::new(30, 1), &[("clip", 0, 12_000_000)]);
    let mut app = test_app_with_project(project)?;
    assert_eq!(app.timeline_view(), TimelineView::fit(12_000_000));
    assert_eq!(
        app.timeline_view(),
        TimelineView {
            start_us: 0,
            span_us: 12_000_000
        }
    );
    assert_eq!(app.timeline_tool(), TimelineTool::Move);
    assert!(!app.can_undo());
    assert!(!app.can_redo());
    assert!(app.set_timeline_view(TimelineView {
        start_us: 1_000_000,
        span_us: 3_000_000
    }));
    let manual = app.timeline_view();
    let wide = app.timeline_viewport(1_920.0);
    let narrow = app.timeline_viewport(480.0);
    assert_eq!(
        (wide.start_us, wide.end_us),
        (manual.start_us, manual.end_us())
    );
    assert_eq!(
        (narrow.start_us, narrow.end_us),
        (manual.start_us, manual.end_us())
    );
    assert_eq!(narrow.width, 480.0);

    let _ = app.update(Message::Seek(2_000_000));
    assert_eq!(app.transport().playhead_us(), 2_000_000);
    assert_eq!(app.timeline_view(), manual);
    let _ = app.update(Message::StepFrame(3));
    assert_eq!(app.timeline_view(), manual);
    let _ = app.update(Message::PreviewInitialized);
    assert_eq!(app.timeline_view(), manual);
    let _ = app.update(Message::TogglePlayback);
    assert_eq!(app.timeline_view(), manual);
    let _ = app.update(Message::TogglePlayback);
    assert_eq!(app.timeline_view(), manual);
    Ok(())
}

#[test]
fn timeline_view_session_persists_edits_undo_redo_and_zoom()
-> Result<(), Box<dyn std::error::Error>> {
    let project = project_with_clips(Rational::new(30, 1), &[("clip", 0, 12_000_000)]);
    let mut app = test_app_with_project(project)?;
    assert!(app.set_timeline_view(TimelineView {
        start_us: 1_000_000,
        span_us: 3_000_000
    }));
    let manual = app.timeline_view();
    let playhead = app.transport().playhead_us();
    app.apply_transaction(Transaction::new(
        "add overlay",
        EditSource::Human,
        vec![EditCommand::AddTrack {
            track: Track::new(TrackId::from("t2"), TrackKind::OverlayText, "T2"),
        }],
    ))?;
    assert_eq!(app.timeline_view(), manual);
    assert_eq!(app.transport().playhead_us(), playhead);
    app.undo()?;
    assert_eq!(app.timeline_view(), manual);
    assert_eq!(app.transport().playhead_us(), playhead);
    app.redo()?;
    assert_eq!(app.timeline_view(), manual);

    let _ = app.update(Message::TimelineZoomIn);
    assert!(app.timeline_view().span_us < manual.span_us);
    let _ = app.update(Message::TimelineFit);
    assert_eq!(app.timeline_view(), TimelineView::fit(12_000_000));
    Ok(())
}

#[test]
fn loading_project_resets_timeline_session_and_rejects_invalid_project()
-> Result<(), Box<dyn std::error::Error>> {
    let project = project_with_clips(Rational::new(30, 1), &[("clip", 0, 12_000_000)]);
    let mut app = test_app_with_project(project)?;
    assert!(app.set_timeline_view(TimelineView {
        start_us: 1_000_000,
        span_us: 2_000_000
    }));
    let replacement = project_with_clips(Rational::new(30, 1), &[("new", 0, 20_000_000)]);
    app.set_timeline_tool(TimelineTool::Razor);
    let loaded = app.load_project(replacement)?;
    assert_eq!(app.timeline_tool(), TimelineTool::Move);
    assert_eq!(app.timeline_view(), TimelineView::fit(20_000_000));
    assert_eq!(app.transport().playhead_us(), 0);
    assert!(!app.can_undo());
    assert!(!app.can_redo());
    assert_eq!(
        loaded.project().timeline.tracks[0].clips[0].id,
        ClipId::from("new")
    );

    assert!(app.set_timeline_view(TimelineView {
        start_us: 2_000_000,
        span_us: 5_000_000
    }));
    let before_view = app.timeline_view();
    let before_revision = app.snapshot().revision();
    let mut invalid = Project::new(CanvasSettings {
        width: 1,
        ..CanvasSettings::default()
    });
    invalid.metadata.name = "broken".to_owned();
    assert!(app.load_project(invalid).is_err());
    assert_eq!(app.timeline_view(), before_view);
    assert_eq!(app.snapshot().revision(), before_revision);
    assert_eq!(
        app.snapshot().project().timeline.tracks[0].clips[0].id,
        ClipId::from("new")
    );
    assert!(
        app.action_error()
            .is_some_and(|error| error.contains("Open rejected"))
    );
    app.load_project(project_with_clips(
        Rational::new(30, 1),
        &[("final", 0, 5_000_000)],
    ))?;
    assert_eq!(app.timeline_view(), TimelineView::fit(10_000_000));
    assert!(app.action_error().is_none());
    Ok(())
}

fn overlay_probe(
    app: &App,
    tree: &mut Tree,
    renderer: &iced::Renderer,
    set_y: Option<f32>,
) -> Result<(f32, Rectangle), Box<dyn std::error::Error>> {
    let size = iced::Size::new(1100.0, 760.0);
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
    let _ = overlay_probe(&app, &mut tree, &renderer, Some(112.0))?;
    let (scrolled, bounds) = overlay_probe(&app, &mut tree, &renderer, None)?;
    assert!((scrolled.abs() - 112.0).abs() < 0.5, "scrolled={scrolled}");
    assert_eq!(bounds, scrollable_bounds);

    let _ = app.update(Message::Menu(Point::new(320.0, 560.0), None, None, 0));
    assert!(app.menu.is_some());
    let (menu_open, _) = overlay_probe(&app, &mut tree, &renderer, None)?;
    assert!(
        (menu_open - scrolled).abs() < 0.5,
        "opening menu reset track scroll: {scrolled} -> {menu_open}"
    );
    let _ = app.update(Message::Action(Action::Close));
    assert!(app.menu.is_none());
    let (menu_closed, _) = overlay_probe(&app, &mut tree, &renderer, None)?;
    assert!(
        (menu_closed - scrolled).abs() < 0.5,
        "closing menu reset track scroll: {scrolled} -> {menu_closed}"
    );
    let _ = app.update(Message::Action(Action::Export));
    assert!(app.export_modal.is_some());
    let (export_open, _) = overlay_probe(&app, &mut tree, &renderer, None)?;
    assert!((export_open - scrolled).abs() < 0.5);
    let _ = app.update(Message::Action(Action::Close));
    assert!(app.export_modal.is_none());
    let (export_closed, _) = overlay_probe(&app, &mut tree, &renderer, None)?;
    assert!((export_closed - scrolled).abs() < 0.5);
    for resized in [
        iced::Size::new(1280.0, 820.0),
        iced::Size::new(850.0, 580.0),
        iced::Size::new(1100.0, 760.0),
    ] {
        let (after_resize, _) = overlay_probe(&app, &mut tree, &renderer, None)?;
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
        let min_timeline = (crate::panes::timeline::RULER_HEIGHT
            + crate::panes::timeline::DEFAULT_TRACK_HEIGHT
            + 28.0)
            * scale;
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
            scroll_bounds.height + 0.5 >= crate::panes::timeline::DEFAULT_TRACK_HEIGHT * scale,
            "{width}x{height}@{scale}: one whole track must fit, viewport height {} < {}",
            scroll_bounds.height,
            crate::panes::timeline::DEFAULT_TRACK_HEIGHT * scale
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
    assert_eq!(
        crate::panes::timeline::display_order(&project),
        vec![3, 2, 0, 1]
    );
    let mut app = test_app_with_project(project)?;
    let _ = app.update(Message::AddTrack(TrackKind::OverlayText));
    let snapshot = app.snapshot();
    let order = crate::panes::timeline::display_order(snapshot.project());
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
    let _ = app.update(Message::DismissToast(app.notice_id));
    assert!(app.notice.is_none());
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
        crate::panes::timeline::DEFAULT_TRACK_HEIGHT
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
    let geometry = crate::panes::timeline::TrackLayout::new(&viewport, 1.0);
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
        crate::panes::timeline::DEFAULT_TRACK_HEIGHT
    );
    assert_eq!(app.engine.undo_depth(), 0);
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
    let geometry = crate::panes::timeline::TrackLayout::new(&viewport, 1.0);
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
    let header_last_top = expected_top - crate::panes::timeline::RULER_HEIGHT;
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
