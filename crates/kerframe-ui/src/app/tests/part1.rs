//! Test group.

use super::*;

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
    settings.save_to(&path)?;
    let loaded = Settings::load_from(&path)?;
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
        theme_overrides: kerframe_core::ThemeOverrides {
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
fn editor_options_connect_engine_transport_scales_and_reset_on_seek()
-> Result<(), Box<dyn std::error::Error>> {
    let mut project = Project::new(CanvasSettings::default());
    let mut overlay = Track::new(TrackId::from("t1"), TrackKind::OverlayText, "Titles");
    overlay.clips.push(Arc::new(Clip::new_text(
        ClipId::from("title"),
        TextClipData::plain("title"),
        0,
        2_000_000,
    )));
    project.push_track(overlay);
    let mut app = test_app_with_project(project)?;
    assert_eq!(app.snapshot().project().timeline.tracks.len(), 1);
    assert!(!app.transport().has_playback());
    assert!(
        app.transport()
            .status_text()
            .contains("test audio disabled")
    );
    let outcome = app.apply_transaction(Transaction::new(
        "add audio lane",
        EditSource::Human,
        vec![EditCommand::AddTrack {
            track: Track::new(TrackId::from("a1"), TrackKind::Audio, "Audio 1"),
        }],
    ))?;
    assert_eq!(outcome.revision, 1);
    assert_eq!(app.snapshot().revision(), 1);
    assert_eq!(app.transport().end_us(), 2_000_000);
    let rejected = app.apply_transaction(Transaction::new(
        "empty transaction",
        EditSource::Human,
        Vec::new(),
    ));
    assert!(rejected.is_err());
    assert_eq!(app.snapshot().revision(), 1);

    let _ = app.update(Message::SetPreviewScale(PreviewScale::Half));
    assert_eq!(app.preview_scale(), PreviewScale::Half);
    assert_eq!(scale_label(app.preview_scale()), "1/2");
    let _ = app.update(Message::SetPreviewScale(PreviewScale::Quarter));
    assert_eq!(app.preview_scale(), PreviewScale::Quarter);
    let _ = app.update(Message::Seek(750_000));
    assert_eq!(app.transport().playhead_us(), 750_000);
    let _ = app.update(Message::StepFrame(1));
    assert_eq!(app.transport().playhead_us(), 766_667);
    assert!(!app.transport().is_playing());
    Ok(())
}

#[test]
fn step_frame_walks_rounded_boundaries_in_both_directions() -> Result<(), Box<dyn std::error::Error>>
{
    for fps in [
        Rational::new(30, 1),
        Rational::new(60, 1),
        Rational::new(30_000, 1_001),
    ] {
        let mut project = Project::new(CanvasSettings {
            fps,
            ..CanvasSettings::default()
        });
        let mut track = Track::new(TrackId::from("t1"), TrackKind::OverlayText, "Titles");
        track.clips.push(Arc::new(Clip::new_text(
            ClipId::from("title"),
            TextClipData::plain("title"),
            0,
            5_000_000,
        )));
        project.push_track(track);
        let mut app = test_app_with_project(project)?;
        let _ = app.update(Message::Seek(fps.frame_to_us_round(5)));
        assert_eq!(app.transport().playhead_us(), fps.frame_to_us_round(5));
        for frame in 6..=60 {
            let _ = app.update(Message::StepFrame(1));
            assert_eq!(
                app.transport().playhead_us(),
                fps.frame_to_us_round(frame),
                "fps={fps:?} forward frame={frame}"
            );
        }
        for frame in (5..60).rev() {
            let _ = app.update(Message::StepFrame(-1));
            assert_eq!(
                app.transport().playhead_us(),
                fps.frame_to_us_round(frame),
                "fps={fps:?} backward frame={frame}"
            );
        }
        let _ = app.update(Message::Seek(0));
        for frame in 1..=60 {
            let _ = app.update(Message::StepFrame(1));
            assert_eq!(
                app.transport().playhead_us(),
                fps.frame_to_us_round(frame),
                "fps={fps:?} from zero frame={frame}"
            );
        }
        for _ in 0..3 {
            let _ = app.update(Message::StepFrame(-1));
        }
        assert_eq!(app.transport().playhead_us(), fps.frame_to_us_round(57));
        let _ = app.update(Message::Seek(0));
        let _ = app.update(Message::StepFrame(-1));
        assert_eq!(app.transport().playhead_us(), 0);
    }
    Ok(())
}

#[test]
fn recovery_snapshot_slot_tracks_apply_undo_redo_and_project_load_revisions()
-> Result<(), Box<dyn std::error::Error>> {
    let slot: Arc<ArcSwapOption<ProjectSnapshot>> = Arc::new(ArcSwapOption::empty());
    let mut app = App::try_from_editor_options_with_init(
        EditorOptions {
            project: Project::new(CanvasSettings::default()),
            project_dir: None,
            project_path: None,
            playback: None,
            playback_error: Some("test audio disabled".to_owned()),
        },
        Settings::default(),
        ThemeRegistry::builtin(),
        None,
        Some(Arc::clone(&slot)),
    )?;
    let initial = slot.load_full().ok_or("initial recovery snapshot")?;
    assert_eq!(initial.revision(), 0);
    let outcome = app.apply_transaction(Transaction::new(
        "add recovery track",
        EditSource::Human,
        vec![EditCommand::AddTrack {
            track: Track::new(TrackId::from("recovery"), TrackKind::Video, "Recovery"),
        }],
    ))?;
    let after_apply = slot.load_full().ok_or("apply recovery snapshot")?;
    assert_eq!(after_apply.revision(), outcome.revision);
    assert_eq!(after_apply.revision(), 1);
    assert_eq!(after_apply.project().timeline.tracks.len(), 1);
    let undone = app.undo()?;
    let after_undo = slot.load_full().ok_or("undo recovery snapshot")?;
    assert_eq!(after_undo.revision(), undone.revision);
    assert_eq!(after_undo.revision(), 2);
    assert!(after_undo.project().timeline.tracks.is_empty());
    let redone = app.redo()?;
    let after_redo = slot.load_full().ok_or("redo recovery snapshot")?;
    assert_eq!(after_redo.revision(), redone.revision);
    assert_eq!(after_redo.revision(), 3);
    assert_eq!(after_redo.project().timeline.tracks.len(), 1);
    let mut replacement = Project::new(CanvasSettings::default());
    replacement.metadata.name = "replacement".to_owned();
    let loaded = app.load_project(replacement)?;
    let after_load = slot.load_full().ok_or("load recovery snapshot")?;
    assert_eq!(after_load.revision(), loaded.revision());
    assert_eq!(after_load.project().metadata.name, "replacement");
    Ok(())
}

#[test]
fn deferred_preview_ready_uses_current_snapshot_and_playhead_without_gpu_workers()
-> Result<(), Box<dyn std::error::Error>> {
    let mut project = Project::new(CanvasSettings::default());
    let mut track = Track::new(TrackId::from("t1"), TrackKind::OverlayText, "Titles");
    track.clips.push(Arc::new(Clip::new_text(
        ClipId::from("title"),
        TextClipData::plain("title"),
        0,
        2_000_000,
    )));
    project.push_track(track);
    let mut app = test_app_with_project(project)?;
    // Arithmetic tests construct App without starting background GPU/audio workers.
    assert!(app.preview.is_none());
    assert!(!app.transport().has_playback());
    // Edit and seek while initialization is still pending.
    app.apply_transaction(Transaction::new(
        "add lane",
        EditSource::Human,
        vec![EditCommand::AddTrack {
            track: Track::new(TrackId::from("a1"), TrackKind::Audio, "Audio"),
        }],
    ))?;
    let _ = app.update(Message::Seek(500_000));
    let current_snapshot = app.snapshot();
    let current_revision = current_snapshot.revision();
    let renderer = Arc::new(PreviewRenderer::spawn(
        |request: &kerframe_render::PreviewRequest| {
            let (width, height) = request.render_dimensions();
            Ok(kerframe_render::RgbaFrame {
                width,
                height,
                data: vec![0; (width * height * 4) as usize],
            })
        },
    )?);
    let preview_for_wait = Arc::clone(&renderer);
    *app.preview_slot
        .lock()
        .map_err(|_| "preview slot poisoned")? = Some(Ok(test_preview_backend(&renderer)));
    let _ = app.update(Message::PreviewInitialized);
    assert!(app.preview.is_some());
    let expected = kerframe_render::PreviewRequest {
        snapshot: Arc::clone(&current_snapshot),
        playhead_us: 500_000,
        preview_scale: app.preview_scale(),
        viewport_width: app.snapshot().project().canvas.width,
        viewport_height: app.snapshot().project().canvas.height,
        preview_override: None,
        interactive_scrub: false,
        bypass_all_fx: false,
        scrub_min_scale: PreviewScale::Eighth,
    };
    let frame = preview_for_wait
        .wait_for_request(&expected, Duration::from_secs(2))
        .ok_or("deferred preview request with current snapshot/playhead")?;
    assert_eq!(frame.pts_us, 500_000);
    assert_eq!(current_snapshot.revision(), current_revision);
    Ok(())
}

#[test]
fn seek_single_click_is_exact_and_series_uses_single_debounce_downscale()
-> Result<(), Box<dyn std::error::Error>> {
    let mut project = Project::new(CanvasSettings {
        width: 64,
        height: 36,
        fps: Rational::new(30, 1),
        sample_rate: 48_000,
        color_space: kerframe_core::ColorSpace::Bt709,
    });
    let mut track = Track::new(TrackId::from("t1"), TrackKind::OverlayText, "Titles");
    track.clips.push(text_clip("title", 0, 5_000_000));
    project.push_track(track);
    let mut app = test_app_with_project(project)?;
    let renderer = Arc::new(PreviewRenderer::spawn(
        |request: &kerframe_render::PreviewRequest| {
            let (width, height) = request.render_dimensions();
            Ok(kerframe_render::RgbaFrame {
                width,
                height,
                data: vec![0; (width * height * 4) as usize],
            })
        },
    )?);
    let backend = test_preview_backend(&renderer);
    *app.preview_slot
        .lock()
        .map_err(|_| "preview slot poisoned")? = Some(Ok(backend));
    let _ = app.update(Message::PreviewInitialized);

    // A single isolated click renders the exact selected scale immediately.
    let _ = app.update(Message::Seek(1_000_000));
    assert!(!app.preview_controller.is_interactive_scrub());
    let exact_request = kerframe_render::PreviewRequest {
        snapshot: Arc::clone(&app.snapshot()),
        playhead_us: app.transport().playhead_us(),
        preview_scale: PreviewScale::Full,
        viewport_width: 64,
        viewport_height: 36,
        preview_override: None,
        interactive_scrub: false,
        bypass_all_fx: false,
        scrub_min_scale: PreviewScale::Eighth,
    };
    let exact_frame = renderer
        .wait_for_request(&exact_request, Duration::from_secs(2))
        .ok_or("single click exact preview frame")?;
    assert_eq!(exact_frame.dimensions(), (64, 36));

    // A rapid series enters interactive scrub with downscaled preview requests.
    let first_generation = app.preview_controller.scrub_generation();
    let _ = app.update(Message::Seek(2_000_000));
    let second_generation = app.preview_controller.scrub_generation();
    assert_ne!(first_generation, second_generation);
    assert!(app.preview_controller.is_interactive_scrub());
    let scrub_request = kerframe_render::PreviewRequest {
        snapshot: Arc::clone(&app.snapshot()),
        playhead_us: app.transport().playhead_us(),
        preview_scale: PreviewScale::Full,
        viewport_width: 64,
        viewport_height: 36,
        preview_override: None,
        interactive_scrub: true,
        bypass_all_fx: false,
        scrub_min_scale: PreviewScale::Eighth,
    };
    let scrub_frame = renderer
        .wait_for_request(&scrub_request, Duration::from_secs(2))
        .ok_or("interactive scrub preview frame")?;
    assert_eq!(
        scrub_frame.dimensions(),
        (16, 9),
        "Full scrubbing must downscale to Quarter resolution"
    );

    // A further rapid seek reschedules the single debounce timer and invalidates the old one.
    let _ = app.update(Message::Seek(2_500_000));
    let latest_generation = app.preview_controller.scrub_generation();
    assert_ne!(second_generation, latest_generation);
    assert!(app.preview_controller.has_pending_scrub_debounce());
    let final_request = kerframe_render::PreviewRequest {
        snapshot: Arc::clone(&app.snapshot()),
        playhead_us: app.transport().playhead_us(),
        preview_scale: PreviewScale::Full,
        viewport_width: 64,
        viewport_height: 36,
        preview_override: None,
        interactive_scrub: false,
        bypass_all_fx: false,
        scrub_min_scale: PreviewScale::Eighth,
    };
    let final_frame = renderer
        .wait_for_request(&final_request, Duration::from_secs(2))
        .ok_or("final full-quality preview frame")?;
    assert_eq!(final_frame.dimensions(), (64, 36));
    assert_ne!(scrub_frame.root_node_hash, final_frame.root_node_hash);
    assert!(!app.preview_controller.is_interactive_scrub());
    assert!(!app.preview_controller.has_pending_scrub_debounce());
    Ok(())
}

#[test]
fn preview_controller_debounce_runs_without_app_messages_and_cancels_on_reset()
-> Result<(), Box<dyn std::error::Error>> {
    let mut project = Project::new(CanvasSettings {
        width: 64,
        height: 36,
        fps: Rational::new(30, 1),
        sample_rate: 48_000,
        color_space: kerframe_core::ColorSpace::Bt709,
    });
    let mut track = Track::new(TrackId::from("t1"), TrackKind::OverlayText, "Titles");
    track.clips.push(text_clip("title", 0, 5_000_000));
    project.push_track(track);
    let mut app = test_app_with_project(project)?;
    let renderer = Arc::new(PreviewRenderer::spawn(
        |request: &kerframe_render::PreviewRequest| {
            let (width, height) = request.render_dimensions();
            Ok(kerframe_render::RgbaFrame {
                width,
                height,
                data: vec![0; (width * height * 4) as usize],
            })
        },
    )?);
    *app.preview_slot
        .lock()
        .map_err(|_| "preview slot poisoned")? = Some(Ok(test_preview_backend(&renderer)));
    let _ = app.update(Message::PreviewInitialized);

    let _ = app.update(Message::Seek(1_000_000));
    let _ = app.update(Message::Seek(1_100_000));
    let stale_generation = app.preview_controller.scrub_generation();
    let _ = app.update(Message::Seek(1_250_000));
    assert_ne!(
        stale_generation,
        app.preview_controller.scrub_generation(),
        "new movement invalidates the previous timer generation"
    );
    assert!(app.preview_controller.has_pending_scrub_debounce());
    let final_request = kerframe_render::PreviewRequest {
        snapshot: Arc::clone(&app.snapshot()),
        playhead_us: 1_250_000,
        preview_scale: PreviewScale::Full,
        viewport_width: 64,
        viewport_height: 36,
        preview_override: None,
        interactive_scrub: false,
        bypass_all_fx: false,
        scrub_min_scale: PreviewScale::Eighth,
    };
    assert!(
        renderer
            .wait_for_request(&final_request, Duration::from_secs(2))
            .is_some(),
        "the controller timer must submit the final exact frame without an App message"
    );
    assert!(!app.preview_controller.has_pending_scrub_debounce());

    // Cancelling a pending debounce leaves no timer and no late exact request.
    let _ = app.update(Message::Seek(2_000_000));
    let _ = app.update(Message::Seek(2_100_000));
    assert!(app.preview_controller.has_pending_scrub_debounce());
    let interactive_request = kerframe_render::PreviewRequest {
        snapshot: Arc::clone(&app.snapshot()),
        playhead_us: 2_100_000,
        preview_scale: PreviewScale::Full,
        viewport_width: 64,
        viewport_height: 36,
        preview_override: None,
        interactive_scrub: true,
        bypass_all_fx: false,
        scrub_min_scale: PreviewScale::Eighth,
    };
    assert!(
        renderer
            .wait_for_request(&interactive_request, Duration::from_secs(2))
            .is_some(),
        "interactive downscaled frame is ready before cancellation"
    );
    app.preview_controller.reset_scrub();
    assert!(!app.preview_controller.has_pending_scrub_debounce());
    assert!(!app.preview_controller.is_interactive_scrub());
    let rendered_before = renderer.rendered_count();
    crate::test_support::pause(SCRUB_DEBOUNCE + Duration::from_millis(20));
    assert_eq!(
        renderer.rendered_count(),
        rendered_before,
        "cancelled timer must not render a stale final frame"
    );
    assert!(!app.preview_controller.has_pending_scrub_debounce());
    Ok(())
}

#[test]
fn transitions_cancel_scrub_and_pending_debounce_including_immediate_play()
-> Result<(), Box<dyn std::error::Error>> {
    let mut project = Project::new(CanvasSettings {
        width: 64,
        height: 36,
        fps: Rational::new(30, 1),
        sample_rate: 48_000,
        color_space: kerframe_core::ColorSpace::Bt709,
    });
    let mut track = Track::new(TrackId::from("t1"), TrackKind::OverlayText, "Titles");
    track.clips.push(text_clip("title", 0, 5_000_000));
    project.push_track(track);
    let mut app = test_app_with_project(project)?;
    let renderer = Arc::new(PreviewRenderer::spawn(
        |request: &kerframe_render::PreviewRequest| {
            let (width, height) = request.render_dimensions();
            Ok(kerframe_render::RgbaFrame {
                width,
                height,
                data: vec![0; (width * height * 4) as usize],
            })
        },
    )?);
    *app.preview_slot
        .lock()
        .map_err(|_| "preview slot poisoned")? = Some(Ok(test_preview_backend(&renderer)));
    let _ = app.update(Message::PreviewInitialized);

    let enter_scrub = |app: &mut App| {
        app.preview_controller.reset_scrub();
        let _ = app.update(Message::Seek(1_000_000));
        let _ = app.update(Message::Seek(1_100_000));
        assert!(app.preview_controller.is_interactive_scrub());
        assert!(app.preview_controller.has_pending_scrub_debounce());
    };

    // Immediate Play cancels scrub and the pending debounce, rendering exact playback.
    enter_scrub(&mut app);
    let _ = app.update(Message::TogglePlayback);
    assert!(app.transport().is_playing());
    assert!(!app.preview_controller.is_interactive_scrub());
    assert!(!app.preview_controller.has_pending_scrub_debounce());
    let _ = app.update(Message::TogglePlayback);

    // StepFrame cancels scrub.
    enter_scrub(&mut app);
    let _ = app.update(Message::StepFrame(1));
    assert!(!app.preview_controller.is_interactive_scrub());
    assert!(!app.preview_controller.has_pending_scrub_debounce());

    // Scale change cancels scrub and uses the new exact scale.
    enter_scrub(&mut app);
    let _ = app.update(Message::SetPreviewScale(PreviewScale::Half));
    assert!(!app.preview_controller.is_interactive_scrub());
    assert_eq!(app.preview_scale(), PreviewScale::Half);
    assert!(!app.preview_controller.has_pending_scrub_debounce());

    // Undo/Redo and MoveClip/engine changes cancel scrub.
    let _ = app.apply_transaction(Transaction::new(
        "add track",
        EditSource::Human,
        vec![EditCommand::AddTrack {
            track: Track::new(TrackId::from("t2"), TrackKind::Video, "Video"),
        }],
    ))?;
    enter_scrub(&mut app);
    let _ = app.update(Message::Undo);
    assert!(!app.preview_controller.is_interactive_scrub());
    assert!(!app.preview_controller.has_pending_scrub_debounce());
    enter_scrub(&mut app);
    let _ = app.update(Message::Redo);
    assert!(!app.preview_controller.is_interactive_scrub());
    assert!(!app.preview_controller.has_pending_scrub_debounce());

    // A cancelled scrub leaves no timer behind.
    enter_scrub(&mut app);
    let _ = app.update(Message::TogglePlayback);
    let _ = app.update(Message::TogglePlayback);
    assert!(!app.preview_controller.has_pending_scrub_debounce());
    assert!(!app.preview_controller.is_interactive_scrub());
    Ok(())
}

#[test]
fn drag_preview_override_survives_scrub_and_final_debounce()
-> Result<(), Box<dyn std::error::Error>> {
    let mut project = Project::new(CanvasSettings {
        width: 64,
        height: 36,
        fps: Rational::new(30, 1),
        sample_rate: 48_000,
        color_space: kerframe_core::ColorSpace::Bt709,
    });
    push_text_track(&mut project, "t1", &[("a", 1_000_000, 2_000_000)]);
    push_text_track(&mut project, "t2", &[]);
    let mut app = test_app_with_project(project)?;
    let renderer = Arc::new(PreviewRenderer::spawn(
        |request: &kerframe_render::PreviewRequest| {
            let (width, height) = request.render_dimensions();
            Ok(kerframe_render::RgbaFrame {
                width,
                height,
                data: vec![0; (width * height * 4) as usize],
            })
        },
    )?);
    *app.preview_slot
        .lock()
        .map_err(|_| "preview slot poisoned")? = Some(Ok(test_preview_backend(&renderer)));
    let _ = app.update(Message::PreviewInitialized);
    app.timeline_tool = TimelineTool::Move;
    let placement = PreviewOverride {
        video_fade: None,
        group: Vec::new(),
        trim: None,
        clip_id: ClipId::from("a"),
        source_start: 1_000_000,
        target_track_id: TrackId::from("t2"),
        timeline_start: 2_200_000,
        position: None,
        scale: None,
        rotation: None,
        crop: None,
        fit: None,
    };
    let snapshot = app.snapshot();
    let token = app.preview_controller.begin_interactive_edit(
        InteractiveEditKind::MoveClip,
        snapshot.identity(),
        snapshot.revision(),
    );
    app.preview_controller
        .move_preview(token, Some(placement.clone()));
    app.preview_controller.reset_scrub();
    let _ = app.update(Message::Seek(1_500_000));
    let _ = app.update(Message::Seek(1_600_000));
    assert!(app.preview_controller.is_interactive_scrub());
    let scrub_request = app.preview_request();
    assert_eq!(scrub_request.preview_override, Some(placement.clone()));
    assert!(scrub_request.interactive_scrub);
    let final_request = kerframe_render::PreviewRequest {
        snapshot: Arc::clone(&app.snapshot()),
        playhead_us: 1_600_000,
        preview_scale: PreviewScale::Full,
        viewport_width: 64,
        viewport_height: 36,
        preview_override: Some(placement),
        interactive_scrub: false,
        bypass_all_fx: false,
        scrub_min_scale: PreviewScale::Eighth,
    };
    assert!(
        renderer
            .wait_for_request(&final_request, Duration::from_secs(2))
            .is_some(),
        "final debounce request must preserve the transient override"
    );
    assert!(!app.preview_request().interactive_scrub);
    app.preview_controller.finish_move_edit(token, true);
    Ok(())
}

#[test]
fn device_lost_message_invokes_composition_handler_once_and_acknowledges_monitor()
-> Result<(), Box<dyn std::error::Error>> {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let calls_handler = Arc::clone(&calls);
    let handler: DeviceLostHandler = Arc::new(move |info| {
        if let Ok(mut calls) = calls_handler.lock() {
            calls.push(info.clone());
        }
    });
    let monitor = Arc::new(DeviceLostMonitor::new());
    let mut app = App::try_from_editor_options_with_runtime(
        EditorOptions {
            project: Project::new(CanvasSettings::default()),
            project_dir: None,
            project_path: None,
            playback: None,
            playback_error: Some("test audio disabled".to_owned()),
        },
        Settings::default(),
        ThemeRegistry::builtin(),
        None,
        None,
        Arc::new(GpuContextSlot::new()),
        Arc::clone(&monitor),
        Some(handler),
    )?;
    let info = DeviceLostInfo {
        reason: "Lost".to_owned(),
        message: "simulated UI GPU loss".to_owned(),
    };
    monitor.report(info.reason.clone(), info.message.clone());
    let pending = monitor.pending().ok_or("monitor stored device lost")?;
    assert_eq!(pending, info);
    let _task = app.update(Message::DeviceLost(pending.clone()));
    assert!(
        monitor.pending().is_none(),
        "UI must acknowledge the report"
    );
    // Duplicate messages/callbacks for the same loss never invoke the handler twice.
    let _task = app.update(Message::DeviceLost(pending));
    let calls = calls.lock().map_err(|_| "calls lock poisoned")?;
    assert_eq!(calls.as_slice(), &[info]);
    assert!(
        app.preview_error()
            .is_some_and(|error| error.contains("simulated UI GPU loss"))
    );
    Ok(())
}

#[tokio::test]
async fn device_lost_subscription_yields_once_until_acknowledged_and_keeps_late_subscriber()
-> Result<(), Box<dyn std::error::Error>> {
    use iced::futures::StreamExt;
    let monitor = Arc::new(DeviceLostMonitor::new());
    let key = DeviceLostSubscriptionKey(Arc::clone(&monitor));
    let mut stream = device_lost_event_stream(&key);
    assert!(iced::futures::poll!(stream.next()).is_pending());
    monitor.report("Lost".to_owned(), "wake".to_owned());
    let info = tokio::time::timeout(Duration::from_secs(2), stream.next())
        .await
        .map_err(|_| "device lost stream timed out")?
        .ok_or("device lost stream ended")?;
    assert_eq!(info.message, "wake");
    // The subscription does not spam the same report while the UI handles it.
    assert!(iced::futures::poll!(stream.next()).is_pending());
    assert_eq!(monitor.pending(), Some(info.clone()));
    // A late subscriber still sees the unhandled report and yields it once.
    let late_key = DeviceLostSubscriptionKey(Arc::clone(&monitor));
    let mut late = device_lost_event_stream(&late_key);
    let late_info = tokio::time::timeout(Duration::from_secs(2), late.next())
        .await
        .map_err(|_| "late device lost stream timed out")?
        .ok_or("late device lost stream ended")?;
    assert_eq!(late_info, info);
    assert!(iced::futures::poll!(late.next()).is_pending());
    monitor.acknowledge(&info);
    assert!(monitor.pending().is_none());
    assert!(iced::futures::poll!(stream.next()).is_pending());
    Ok(())
}

#[tokio::test]
async fn early_run_exit_still_processes_unhandled_device_lost_once()
-> Result<(), Box<dyn std::error::Error>> {
    use iced::futures::StreamExt;
    let calls = Arc::new(Mutex::new(Vec::new()));
    let calls_handler = Arc::clone(&calls);
    let handler: DeviceLostHandler = Arc::new(move |info| {
        if let Ok(mut calls) = calls_handler.lock() {
            calls.push(info.clone());
        }
    });
    let monitor = Arc::new(DeviceLostMonitor::new());
    let slot = Arc::new(GpuContextSlot::new());
    let key = DeviceLostSubscriptionKey(Arc::clone(&monitor));
    let mut stream = device_lost_event_stream(&key);
    monitor.report("Lost".to_owned(), "lost before UI message".to_owned());
    // Simulate the subscription reading the event while application.run() exits with an
    // error before Message::DeviceLost is delivered/handled.
    let read = tokio::time::timeout(Duration::from_secs(2), stream.next())
        .await
        .map_err(|_| "device lost stream timed out")?
        .ok_or("device lost stream ended")?;
    assert_eq!(read.message, "lost before UI message");
    finish_application_run(&slot, &monitor, Some(&handler));
    finish_application_run(&slot, &monitor, Some(&handler));
    let calls = calls.lock().map_err(|_| "calls lock poisoned")?;
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].message, "lost before UI message");
    assert!(monitor.pending().is_none());
    Ok(())
}

#[test]
fn boot_fallback_keeps_runtime_objects_handler_and_empty_recovery_snapshot()
-> Result<(), Box<dyn std::error::Error>> {
    let slot = Arc::new(GpuContextSlot::new());
    let monitor = Arc::new(DeviceLostMonitor::new());
    let calls = Arc::new(Mutex::new(Vec::new()));
    let calls_handler = Arc::clone(&calls);
    let handler: DeviceLostHandler = Arc::new(move |info| {
        if let Ok(mut calls) = calls_handler.lock() {
            calls.push(info.clone());
        }
    });
    let recovery_slot = Arc::new(ArcSwapOption::<ProjectSnapshot>::empty());
    let invalid_project = Project::new(CanvasSettings {
        width: 0,
        height: 0,
        ..CanvasSettings::default()
    });
    let mut app = boot_editor_or_fallback(
        EditorOptions {
            project: invalid_project,
            project_dir: None,
            project_path: None,
            playback: None,
            playback_error: Some("test audio disabled".to_owned()),
        },
        None,
        Some(Arc::clone(&recovery_slot)),
        Settings::default(),
        ThemeRegistry::builtin(),
        Arc::clone(&slot),
        Arc::clone(&monitor),
        Some(handler),
    );
    assert!(
        Arc::ptr_eq(&app.gpu_slot, &slot),
        "fallback must keep the original GPU context slot"
    );
    assert!(
        Arc::ptr_eq(&app.device_lost_monitor, &monitor),
        "fallback must keep the original device-lost monitor"
    );
    let initial = recovery_slot
        .load_full()
        .ok_or("fallback stores an empty recovery project snapshot")?;
    assert_eq!(initial.revision(), 0);
    assert!(initial.project().timeline.tracks.is_empty());
    assert_eq!(initial.project().canvas, CanvasSettings::default());

    monitor.report("Lost".to_owned(), "fallback loss".to_owned());
    let info = monitor.pending().ok_or("monitor retains report")?;
    let _ = app.update(Message::DeviceLost(info));
    let calls = calls.lock().map_err(|_| "calls lock poisoned")?;
    assert_eq!(calls.len(), 1, "fallback retains the composition handler");
    assert_eq!(calls[0].message, "fallback loss");
    Ok(())
}

#[test]
fn deferred_playback_error_keeps_current_snapshot_and_silent_position()
-> Result<(), Box<dyn std::error::Error>> {
    let mut app = test_app_with_project(Project::new(CanvasSettings::default()))?;
    app.transport().update_end_us(1_000_000);
    let _ = app.update(Message::Seek(400_000));
    let _ = app.update(Message::TogglePlayback);
    assert!(app.transport().is_playing());
    crate::test_support::pause(Duration::from_millis(15));
    let before = app.transport().playhead_us();
    let snapshot_before = app.snapshot();
    *app.playback_slot
        .lock()
        .map_err(|_| "playback slot poisoned")? =
        Some(Err("deferred device unavailable".to_owned()));
    let _ = app.update(Message::PlaybackInitialized);
    assert!(app.transport().is_playing());
    assert!(app.transport().playhead_us() >= before);
    assert_eq!(app.snapshot().revision(), snapshot_before.revision());
    assert_eq!(app.snapshot().identity(), snapshot_before.identity());
    assert!(
        app.transport()
            .status_text()
            .contains("Audio unavailable: deferred device unavailable")
    );
    assert!(
        app.transport()
            .apply_playback_event(kerframe_audio::PlaybackEvent::EndOfInput)
    );
    assert_eq!(app.transport().status_text(), "End of input");
    app.transport().seek(100_000);
    assert!(
        app.transport()
            .status_text()
            .contains("Audio unavailable: deferred device unavailable"),
        "seek back must restore the unavailable status, not a generic ready fallback"
    );
    Ok(())
}

#[tokio::test]
async fn event_stream_wakes_for_silent_end_without_polling_and_ends_cleanly()
-> Result<(), Box<dyn std::error::Error>> {
    use iced::futures::StreamExt;
    let transport = Arc::new(Transport::new(None, None, 10_000));
    let key = TransportSubscriptionKey(Arc::clone(&transport));
    let mut stream = transport_event_stream(&key);
    transport.play();
    let item = tokio::time::timeout(Duration::from_secs(2), stream.next())
        .await
        .map_err(|_| "silent end event stream timed out")?
        .ok_or("silent end stream ended unexpectedly")?;
    let TransportStreamEvent::Playback(item) = item else {
        return Err("expected playback event".into());
    };
    assert!(item.silent);
    assert_eq!(item.event, kerframe_audio::PlaybackEvent::EndOfInput);
    assert_eq!(transport.status_text(), "End of input");
    assert!(!transport.status_text().contains("Audio"));
    assert!(!transport.is_playing());
    // Dropping the transport makes the weak stream complete cleanly with no task leak.
    let transport = Arc::new(Transport::new(None, None, 1_000_000));
    let key = TransportSubscriptionKey(Arc::clone(&transport));
    let mut stream = transport_event_stream(&key);
    assert!(iced::futures::poll!(stream.next()).is_pending());
    drop(transport);
    drop(key);
    assert!(
        tokio::time::timeout(Duration::from_secs(1), stream.next())
            .await
            .map_err(|_| "stream did not complete after transport drop")?
            .is_none()
    );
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

#[test]
fn dismissing_rejected_cut_only_clears_the_banner() -> Result<(), Box<dyn std::error::Error>> {
    let project = project_with_clips(Rational::new(30, 1), &[("clip", 0, 5_000_000)]);
    let mut app = test_app_with_project(project)?;
    let _ = app.update(Message::Seek(1_000_000));
    let _ = app.update(Message::SetTimelineTool(TimelineTool::Razor));
    let _ = app.update(Message::SetTimelineTool(TimelineTool::Razor));
    let _ = app.update(Message::SplitClip {
        clip_id: ClipId::from("clip"),
        at_us: 0,
    });
    assert!(app.action_error().is_some());
    let revision = app.snapshot().revision();
    let _ = app.update(Message::DismissActionError);
    assert!(app.action_error().is_none());
    assert_eq!(app.snapshot().revision(), revision);
    assert_eq!(app.transport().playhead_us(), 1_000_000);
    assert_eq!(app.timeline_tool(), TimelineTool::Razor);
    assert!(!app.can_undo());
    assert!(!app.can_redo());
    Ok(())
}

fn razor_clips_app() -> Result<(App, Rectangle, canvas::Cache), Box<dyn std::error::Error>> {
    let project = project_with_clips(
        Rational::new(30_000, 1_001),
        &[("clip-a", 0, 2_000_000), ("clip-b", 2_000_000, 2_000_000)],
    );
    let mut app = test_app_with_project(project)?;
    let bounds = Rectangle {
        x: 40.0,
        y: 20.0,
        width: 1_000.0,
        height: 300.0,
    };
    let cache = canvas::Cache::new();
    let _ = app.update(Message::SetTimelineTool(TimelineTool::Razor));
    assert_eq!(app.timeline_tool(), TimelineTool::Razor);
    Ok((app, bounds, cache))
}

#[test]
fn razor_split_uses_project_frame_grid_once_and_undo_redo_controls()
-> Result<(), Box<dyn std::error::Error>> {
    let (mut app, bounds, cache) = razor_clips_app()?;
    let mut state = TimelineState::default();
    let viewport = app.timeline_view().viewport(bounds.width);
    let point_a = Point::new(bounds.x + viewport.time_to_x(1_000_000), bounds.y + 50.0);
    let program = timeline_program(&app, &cache);
    assert_eq!(
        timeline_interaction(&program, &state, bounds, point_a),
        mouse::Interaction::Crosshair
    );
    let (message, status) =
        timeline_press(&program, &mut state, bounds, point_a).ok_or("razor press")?;
    assert_eq!(status, iced::event::Status::Captured);
    assert_eq!(
        message,
        Some(Message::SplitClip {
            clip_id: ClipId::from("clip-a"),
            at_us: 1_001_000
        })
    );
    if let Some(message) = message {
        let _ = app.update(message);
    }
    assert_eq!(app.snapshot().revision(), 1);
    assert_eq!(app.engine.undo_depth(), 1);
    assert_eq!(app.engine.undo_label(), Some("Razor split"));
    assert!(app.can_undo());
    assert!(!app.can_redo());
    let snapshot = app.snapshot();
    let clips = &snapshot.project().timeline.tracks[0].clips;
    assert_eq!(clips.len(), 3);
    assert_eq!(clips[0].duration, 1_001_000);
    assert_eq!(clips[1].timeline_start, 1_001_000);
    assert_eq!(clips[1].timeline_end(), 2_000_000);
    assert_eq!(clips[2].id, ClipId::from("clip-b"));
    Ok(())
}

#[test]
fn razor_release_and_repeated_press_do_not_make_second_cut()
-> Result<(), Box<dyn std::error::Error>> {
    let (mut app, bounds, cache) = razor_clips_app()?;
    let mut state = TimelineState::default();
    let viewport = app.timeline_view().viewport(bounds.width);
    let point_a = Point::new(bounds.x + viewport.time_to_x(1_000_000), bounds.y + 50.0);
    let program = timeline_program(&app, &cache);
    let (message, _) =
        timeline_press(&program, &mut state, bounds, point_a).ok_or("razor press")?;
    if let Some(message) = message {
        let _ = app.update(message);
    }
    assert!(
        timeline_release(&program, &mut state, bounds, point_a).is_none(),
        "release must not make a second cut"
    );
    assert_eq!(app.snapshot().revision(), 1);
    assert_eq!(app.engine.undo_depth(), 1);

    let program = timeline_program(&app, &cache);
    let (message, status) =
        timeline_press(&program, &mut state, bounds, point_a).ok_or("same-point press")?;
    assert_eq!(message, None, "rounded boundary equals clip edge");
    assert_eq!(status, iced::event::Status::Captured);
    assert_eq!(app.snapshot().revision(), 1);
    assert_eq!(app.engine.undo_depth(), 1);
    Ok(())
}

#[test]
fn razor_second_split_adds_cut_to_second_clip() -> Result<(), Box<dyn std::error::Error>> {
    let (mut app, bounds, cache) = razor_clips_app()?;
    let mut state = TimelineState::default();
    let viewport = app.timeline_view().viewport(bounds.width);
    let point_a = Point::new(bounds.x + viewport.time_to_x(1_000_000), bounds.y + 50.0);
    let program = timeline_program(&app, &cache);
    let (message, _) =
        timeline_press(&program, &mut state, bounds, point_a).ok_or("razor press")?;
    if let Some(message) = message {
        let _ = app.update(message);
    }
    let point_b = Point::new(bounds.x + viewport.time_to_x(3_000_000), bounds.y + 50.0);
    let program = timeline_program(&app, &cache);
    let (message, _) =
        timeline_press(&program, &mut state, bounds, point_b).ok_or("second split press")?;
    assert_eq!(
        message,
        Some(Message::SplitClip {
            clip_id: ClipId::from("clip-b"),
            at_us: 3_003_000
        })
    );
    if let Some(message) = message {
        let _ = app.update(message);
    }
    assert_eq!(app.snapshot().revision(), 2);
    assert_eq!(app.engine.undo_depth(), 2);
    assert_eq!(app.snapshot().project().timeline.tracks[0].clips.len(), 4);
    Ok(())
}

#[test]
fn razor_undo_redo_restores_cuts_and_preserves_view_and_playhead()
-> Result<(), Box<dyn std::error::Error>> {
    let (mut app, _bounds, _cache) = razor_clips_app()?;
    let _ = app.update(Message::SplitClip {
        clip_id: ClipId::from("clip-a"),
        at_us: 1_001_000,
    });
    let _ = app.update(Message::SplitClip {
        clip_id: ClipId::from("clip-b"),
        at_us: 3_003_000,
    });
    assert_eq!(app.snapshot().revision(), 2);
    assert_eq!(app.engine.undo_depth(), 2);
    assert_eq!(app.snapshot().project().timeline.tracks[0].clips.len(), 4);
    assert!(app.set_timeline_view(TimelineView {
        start_us: 500_000,
        span_us: 4_000_000
    }));
    let _ = app.update(Message::Seek(750_000));
    let manual = app.timeline_view();
    let playhead = app.transport().playhead_us();
    let _ = app.update(Message::Undo);
    assert_eq!(
        (
            app.snapshot().revision(),
            app.snapshot().project().timeline.tracks[0].clips.len(),
            app.can_undo(),
            app.can_redo(),
            app.timeline_view(),
            app.transport().playhead_us(),
        ),
        (3, 3, true, true, manual, playhead)
    );
    let _ = app.update(Message::Undo);
    assert_eq!(
        (
            app.snapshot().revision(),
            app.snapshot().project().timeline.tracks[0].clips.len(),
            app.can_undo(),
            app.can_redo(),
        ),
        (4, 2, false, true)
    );
    let _ = app.update(Message::Redo);
    let _ = app.update(Message::Redo);
    assert_eq!(
        (
            app.snapshot().revision(),
            app.snapshot().project().timeline.tracks[0].clips.len(),
            app.can_undo(),
            app.can_redo(),
            app.action_error(),
            app.timeline_view(),
            app.transport().playhead_us(),
        ),
        (6, 4, true, false, None, manual, playhead)
    );
    Ok(())
}

#[test]
fn failed_undo_redo_and_invalid_split_preserve_revision() -> Result<(), Box<dyn std::error::Error>>
{
    let (mut app, _bounds, _cache) = razor_clips_app()?;
    let _ = app.update(Message::SplitClip {
        clip_id: ClipId::from("clip-a"),
        at_us: 1_001_000,
    });
    let _ = app.update(Message::SplitClip {
        clip_id: ClipId::from("clip-b"),
        at_us: 3_003_000,
    });
    assert_eq!(app.snapshot().revision(), 2);
    let _ = app.update(Message::Undo);
    let _ = app.update(Message::Undo);
    assert_eq!(app.snapshot().revision(), 4);
    assert!(!app.can_undo());
    let _ = app.update(Message::Undo);
    assert_eq!(app.snapshot().revision(), 4);
    assert!(
        app.action_error()
            .is_some_and(|error| error.contains("Undo failed"))
    );
    let _ = app.update(Message::Redo);
    let _ = app.update(Message::Redo);
    assert_eq!(app.snapshot().revision(), 6);
    assert!(!app.can_redo());
    let _ = app.update(Message::Redo);
    assert_eq!(app.snapshot().revision(), 6);
    assert!(
        app.action_error()
            .is_some_and(|error| error.contains("Redo failed"))
    );
    let _ = app.update(Message::SplitClip {
        clip_id: ClipId::from("clip-a"),
        at_us: 0,
    });
    assert_eq!(app.snapshot().revision(), 6);
    assert!(
        app.action_error()
            .is_some_and(|error| error.contains("Edit rejected"))
    );
    let _ = app.update(Message::Undo);
    assert_eq!(app.snapshot().revision(), 7);
    assert!(app.action_error().is_none());
    Ok(())
}

fn razor_hit_app() -> Result<(App, Rectangle, canvas::Cache), Box<dyn std::error::Error>> {
    let mut project = project_with_clips(
        Rational::new(30, 1),
        &[("left", 0, 2_000_000), ("right", 2_000_000, 2_000_000)],
    );
    push_text_track(&mut project, "t2", &[("other", 0, 4_000_000)]);
    let mut app = test_app_with_project(project)?;
    let bounds = Rectangle {
        x: 40.0,
        y: 30.0,
        width: 800.0,
        height: 300.0,
    };
    let cache = canvas::Cache::new();
    let _ = app.update(Message::SetTimelineTool(TimelineTool::Razor));
    Ok((app, bounds, cache))
}

#[test]
fn razor_rejects_seam_empty_and_outside_presses() -> Result<(), Box<dyn std::error::Error>> {
    let (app, bounds, cache) = razor_hit_app()?;
    let mut state = TimelineState::default();
    let viewport = app.timeline_view().viewport(bounds.width);
    let track0_y = bounds.y + 106.0;
    let seam_x = bounds.x + viewport.time_to_x(2_000_000);
    let program = timeline_program(&app, &cache);
    let (message, status) =
        timeline_press(&program, &mut state, bounds, Point::new(seam_x, track0_y))
            .ok_or("seam press")?;
    assert_eq!(message, None);
    assert_eq!(status, iced::event::Status::Captured);
    let (message, _) = timeline_press(
        &program,
        &mut state,
        bounds,
        Point::new(bounds.x + viewport.time_to_x(6_000_000), track0_y),
    )
    .ok_or("empty press")?;
    assert_eq!(message, None);
    assert_eq!(
        timeline_press(
            &program,
            &mut state,
            bounds,
            Point::new(bounds.x - 5.0, track0_y),
        ),
        None,
        "press outside bounds is ignored"
    );
    assert_eq!(app.snapshot().revision(), 0);
    assert_eq!(app.engine.undo_depth(), 0);
    Ok(())
}

#[test]
fn razor_locked_tracks_report_not_allowed_and_block_splits()
-> Result<(), Box<dyn std::error::Error>> {
    let (mut app, bounds, cache) = razor_hit_app()?;
    let mut state = TimelineState::default();
    let viewport = app.timeline_view().viewport(bounds.width);
    let track0_y = bounds.y + 106.0;
    let track1_y = bounds.y + 50.0;
    let seam_x = bounds.x + viewport.time_to_x(2_000_000);
    app.set_track_locked(TrackId::from("t1"), true);
    let _ = app.update(Message::SplitClip {
        clip_id: ClipId::from("left"),
        at_us: 1_000_000,
    });
    assert_eq!(app.engine.undo_depth(), 1);
    let program = timeline_program(&app, &cache);
    let left_point = Point::new(bounds.x + viewport.time_to_x(1_000_000), track0_y);
    let (message, status) =
        timeline_press(&program, &mut state, bounds, left_point).ok_or("locked press")?;
    assert_eq!(message, None);
    assert_eq!(status, iced::event::Status::Captured);
    assert_eq!(
        timeline_interaction(&program, &state, bounds, left_point),
        mouse::Interaction::NotAllowed
    );
    assert_eq!(app.snapshot().revision(), 1);

    app.set_track_locked(TrackId::from("t1"), false);
    app.set_track_locked(TrackId::from("t2"), true);
    let program = timeline_program(&app, &cache);
    let (message, _) = timeline_press(&program, &mut state, bounds, Point::new(seam_x, track1_y))
        .ok_or("locked second track press")?;
    assert_eq!(message, None);
    app.set_track_locked(TrackId::from("t2"), false);
    let program = timeline_program(&app, &cache);
    let (message, _) =
        timeline_press(&program, &mut state, bounds, left_point).ok_or("split press")?;
    assert_eq!(
        message,
        Some(Message::SplitClip {
            clip_id: ClipId::from("left"),
            at_us: 1_000_000
        })
    );
    if let Some(message) = message {
        let _ = app.update(message);
    }
    assert_eq!(app.snapshot().revision(), 5);
    Ok(())
}

#[test]
fn razor_and_move_ruler_scrub_track_playhead_without_edit_revision()
-> Result<(), Box<dyn std::error::Error>> {
    let (mut app, bounds, cache) = razor_hit_app()?;
    let mut state = TimelineState::default();
    let viewport = app.timeline_view().viewport(bounds.width);
    let ruler_y = bounds.y + 10.0;
    let program = timeline_program(&app, &cache);
    let ruler_point = Point::new(bounds.x + viewport.time_to_x(1_500_000), ruler_y);
    let (message, status) =
        timeline_press(&program, &mut state, bounds, ruler_point).ok_or("ruler press")?;
    assert_eq!(message, None);
    assert_eq!(status, iced::event::Status::Captured);
    assert_eq!(app.transport().playhead_us(), 1_500_000);
    assert_eq!(app.snapshot().revision(), 0);
    let (message, status) = timeline_release(
        &program,
        &mut state,
        bounds,
        Point::new(bounds.x + viewport.time_to_x(3_000_000), ruler_y),
    )
    .ok_or("ruler release")?;
    assert_eq!(message, None);
    assert_eq!(status, iced::event::Status::Captured);
    assert_eq!(app.transport().playhead_us(), 3_000_000);

    let _ = app.update(Message::SetTimelineTool(TimelineTool::Move));
    assert_eq!(app.timeline_tool(), TimelineTool::Move);
    let mut state = TimelineState::default();
    let program = timeline_program(&app, &cache);
    let point = Point::new(bounds.x + viewport.time_to_x(500_000), ruler_y);
    assert_eq!(
        timeline_interaction(&program, &state, bounds, point),
        mouse::Interaction::ResizingHorizontally
    );
    let (message, status) =
        timeline_press(&program, &mut state, bounds, point).ok_or("scrub press")?;
    assert_eq!(message, None);
    assert_eq!(status, iced::event::Status::Captured);
    assert_eq!(app.transport().playhead_us(), 500_000);
    assert_eq!(app.snapshot().revision(), 0);
    assert_eq!(
        timeline_interaction(&program, &state, bounds, point),
        mouse::Interaction::ResizingHorizontally
    );
    Ok(())
}

#[test]
fn middle_drag_coalesces_pointer_motion() -> Result<(), Box<dyn std::error::Error>> {
    let app = test_app_with_project(widget_project())?;
    let cache = canvas::Cache::new();
    let program = timeline_program(&app, &cache);
    let mut state = TimelineState::default();
    let bounds = widget_bounds();
    let start = Point::new(120., 70.);
    seed_timeline_geometry(&program, &mut state, bounds, start);
    let mut send = |event, point| {
        timeline_mouse_update(&program, &mut state, &event, bounds, point).and_then(|v| v.0)
    };
    assert!(
        send(
            canvas::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Middle)),
            start
        )
        .is_none()
    );
    for x in [125., 133., 145.] {
        let position = Point::new(x, 70.);
        assert!(
            send(
                canvas::Event::Mouse(mouse::Event::CursorMoved { position }),
                position
            )
            .is_none()
        );
    }
    assert!(matches!(
        send(
            canvas::Event::Window(iced::window::Event::RedrawRequested(Instant::now())),
            start
        ),
        Some(Message::TimelineWheel {
            delta: mouse::ScrollDelta::Pixels { x: 25., y: 0. },
            ..
        })
    ));
    Ok(())
}
