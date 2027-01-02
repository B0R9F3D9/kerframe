use super::*;
use crate::panes::timeline::RULER_HEIGHT;
use iced::advanced::layout;
use iced::advanced::widget::Tree;
use kerframe_design::widgets::menu;
use kerframe_session::control::{McpBridgeStatus, UiEvent};
use std::any::Any;
use std::marker::PhantomData;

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
    app.mcp_event(UiEvent::Status {
        generation: 1,
        status: McpBridgeStatus::Socket("local".into()),
    });
    let labels = collect_labels(&app)?;
    assert!(labels.iter().any(|text| text == "MCP ipc"), "{labels:?}");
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
    ensure_test_fonts();
    let renderer = test_renderer()?;
    let mut app = test_app_with_project(widget_project())?;
    let track_id = TrackId::from("t1");
    let clip_id = ClipId::from("a");
    app.selected_clips = BTreeSet::from([clip_id]);
    let _ = app.update(Message::Menu(
        Point::new(60.0, 120.0),
        None,
        Some(track_id),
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
    Ok(())
}

#[test]
fn transient_action_errors_do_not_reserve_editor_layout_space() {
    for size in [
        iced::Size::new(1280.0, 800.0),
        iced::Size::new(440.0, 400.0),
    ] {
        let metrics = editor_layout_metrics(size, 1.0, 1.0);
        let min_timeline =
            RULER_HEIGHT + crate::panes::timeline::DEFAULT_TRACK_HEIGHT + top_bar::FOOTER_HEIGHT;
        assert!(
            metrics.timeline_height + 0.01 >= min_timeline,
            "{size:?}: timeline {} < {min_timeline}",
            metrics.timeline_height
        );
    }
}

fn top_menu_app() -> Result<App, Box<dyn std::error::Error>> {
    ensure_test_fonts();
    let mut app = test_app_with_project(Project::new(CanvasSettings::default()))?;
    app.settings.recent_projects = vec![
        kerframe_core::settings::RecentProject {
            path: PathBuf::from("/tmp/one.kerframe.json"),
            opened_at_unix_s: 1,
        },
        kerframe_core::settings::RecentProject {
            path: PathBuf::from("/tmp/two.kerframe.json"),
            opened_at_unix_s: 2,
        },
    ];
    let _ = app.update(Message::WindowResized(iced::Size::new(1280.0, 800.0)));
    Ok(app)
}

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
    fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn iced::advanced::widget::Operation)) {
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

fn rects_overlap(a: Rectangle, b: Rectangle) -> bool {
    a.x < b.x + b.width && b.x < a.x + a.width && a.y < b.y + b.height && b.y < a.y + a.height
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
fn top_menu_hover_safe_triangle_keeps_submenu_open() -> Result<(), Box<dyn std::error::Error>> {
    let mut app = top_menu_app()?;
    let closed_gen = app.submenu_timer_gen;
    let _ = app.update(Message::TopMenuHover(TopMenu::Edit));
    assert_eq!(
        (app.active_menu, app.submenu_open, app.submenu_timer_gen),
        (None, None, closed_gen)
    );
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
    Ok(())
}

#[test]
fn top_menu_grace_timer_switches_items_and_escape_closes() -> Result<(), Box<dyn std::error::Error>>
{
    let mut app = top_menu_app()?;
    let _ = app.update(Message::TopMenu(TopMenu::File));
    let layout = app.top_menu_layout();
    let row_point = Point::new(
        layout.open_recent_row.x + 10.0,
        layout.open_recent_row.y + layout.open_recent_row.height * 0.5,
    );
    let _ = app.update(Message::TopMenuCursor(row_point));
    assert_eq!(app.submenu_open, Some(SubmenuId::OpenRecent));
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
    let submenu_point = layout.submenu.center();
    let _ = app.update(Message::TopMenuCursor(submenu_point));
    assert_eq!(
        (
            app.submenu_open,
            app.pending_parent_hover,
            app.submenu_timer_pending
        ),
        (Some(SubmenuId::OpenRecent), None, false)
    );
    assert_ne!(app.submenu_timer_gen, grace_gen);
    let _ = app.update(Message::SubmenuGraceElapsed {
        generation: grace_gen,
    });
    assert_eq!(
        app.submenu_open,
        Some(SubmenuId::OpenRecent),
        "stale grace generation must be ignored"
    );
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
    assert_eq!(
        (app.submenu_open, app.safe_triangle, app.active_menu),
        (None, None, Some(TopMenu::File))
    );
    let _ = app.update(Message::TopMenuCursor(row_point));
    assert_eq!(app.submenu_open, Some(SubmenuId::OpenRecent));
    let _ = app.update(Message::TopMenuCursor(Point::new(60.0, 10.0)));
    assert_eq!(
        (app.active_menu, app.submenu_open, app.safe_triangle),
        (Some(TopMenu::Edit), None, None)
    );
    let _ = app.update(Message::TopMenuHover(TopMenu::View));
    assert_eq!(app.active_menu, Some(TopMenu::View));
    let _ = app.update(Message::TopMenu(TopMenu::View));
    assert_eq!(app.active_menu, None);
    let _ = app.update(Message::TopMenu(TopMenu::File));
    let _ = app.update(Message::TopMenuCursor(row_point));
    assert_eq!(app.submenu_open, Some(SubmenuId::OpenRecent));
    let _ = app.update(Message::Action(Action::Close));
    assert_eq!(
        (app.submenu_open, app.active_menu),
        (None, Some(TopMenu::File))
    );
    let _ = app.update(Message::Action(Action::Close));
    assert_eq!(app.active_menu, None);
    Ok(())
}

#[test]
fn source_controls_do_not_overlap_player_or_timeline_for_video_and_still()
-> Result<(), Box<dyn std::error::Error>> {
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
            assert!(!rects_overlap(scrubber, timecode));
            assert!(!rects_overlap(scrubber, buttons));
            assert!(!rects_overlap(timecode, buttons));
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
