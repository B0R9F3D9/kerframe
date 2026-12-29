//! Tests for the parent module.

use crate::app::App;
use crate::app::tests::{test_app_with_project, test_renderer};
use crate::browser_directory as directory;
use crate::browser_types::ViewMode;
use crate::gpu_primitives::BrowserFilmstripPrimitive;
use crate::panes::browser::cards::{
    BrowserCardsService, CardRef, PREVIEW_FAST_MAX_WIDTH, PreviewKey, TOOLTIP_PREVIEW_MAX_HEIGHT,
    TOOLTIP_PREVIEW_MAX_WIDTH,
};
use crate::panes::browser::list::*;
use crate::panes::browser::{cards, item_draw::inspect_lines};
use crate::protocol::Message;
use iced::advanced::layout::{self, Layout};
use iced::advanced::widget::{Tree, Widget, tree};
use iced::advanced::{Renderer as _, Shell};
use iced::time::Instant;
use iced::widget::canvas;
use iced::{Element, Point, Rectangle, Size, Theme, Vector};
use kerframe_core::{CanvasSettings, Project};
use kerframe_design::{fonts, theme::ThemeTokens};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

#[test]
fn inspection_formats_size_date_and_usage() {
    let lines = inspect_lines(
        Path::new("folder/take.mp4"),
        None,
        Some((14_200_000, 86400)),
        Some(3),
    );
    assert_eq!(lines[0], "take.mp4");
    assert!(lines[1].contains("14.2 MB"));
    assert!(lines.iter().any(|v| v.contains("Used ×3")));
}
#[test]
fn options_keep_scroll_and_widget_state() -> Result<(), Box<dyn std::error::Error>> {
    fn find(tree: &mut Tree) -> Option<&mut ListState> {
        if tree.tag == tree::Tag::of::<ListState>() {
            return Some(tree.state.downcast_mut());
        }
        tree.children.iter_mut().find_map(find)
    }
    let mut app = test_app_with_project(Project::new(CanvasSettings::default()))?;
    let dir = tempfile::tempdir()?;
    for i in 0..50 {
        std::fs::write(dir.path().join(i.to_string()), [])?;
    }
    let snapshot = directory::scan_arc(dir.path(), &app.browser.generation, 0)?;
    app.browser
        .apply_snapshot(dir.path().to_owned(), snapshot, false);
    let mut tree = Tree::new(app.explorer(320.));
    find(&mut tree).ok_or("list")?.scroll = 220.;
    for open in [true, false] {
        app.browser.options = open;
        tree.diff(app.explorer(320.));
        assert_eq!(find(&mut tree).ok_or("list")?.scroll, 220.);
    }
    Ok(())
}
#[derive(Clone)]
struct TooltipModel<'a> {
    path: PathBuf,
    tokens: &'a ThemeTokens,
    visual: bool,
}

impl CardListModel for TooltipModel<'_> {
    fn inspection_theme(&self) -> Option<&ThemeTokens> {
        Some(self.tokens)
    }
    fn scroll_epoch(&self) -> u64 {
        1
    }
    fn model_revision(&self) -> u64 {
        1
    }
    fn row_count(&self) -> usize {
        1
    }
    fn row_top(&self, _row: usize, _width: f32) -> f32 {
        0.0
    }
    fn row_height(&self, _row: usize, _width: f32) -> f32 {
        30.0
    }
    fn total_height(&self, _width: f32) -> f32 {
        30.0
    }
    fn row_at(&self, y: f32, _width: f32) -> Option<usize> {
        (0.0..30.0).contains(&y).then_some(0)
    }
    fn cell_count(&self, _row: usize) -> usize {
        1
    }
    fn cell_at(&self, _row: usize, _x: f32, width: f32) -> Option<(usize, Rectangle)> {
        Some((
            0,
            Rectangle {
                x: 0.0,
                y: 0.0,
                width,
                height: 30.0,
            },
        ))
    }
    fn cell_visual(&self, _row: usize, _col: usize) -> bool {
        self.visual
    }
    fn cell_inspectable(&self, _row: usize, _col: usize) -> bool {
        true
    }
    fn cell_ref(&self, _row: usize, _col: usize) -> Option<CardRef> {
        Some(CardRef::File {
            path: self.path.clone(),
            visual: true,
        })
    }
    fn thumb_rect(&self, _row: usize, _col: usize, _width: f32) -> Option<Rectangle> {
        None
    }
    fn draw_row(
        &self,
        _frame: &mut canvas::Frame,
        _row: usize,
        _row_top: f32,
        _width: f32,
        _hover: Option<(usize, u8)>,
    ) {
    }
    fn activate(&self, _: usize, _: usize, _: bool, _: Point) -> Option<Message> {
        None
    }
    fn right_click(&self, _: usize, _: usize, _: Point) -> Option<Message> {
        None
    }
    fn empty_right_click(&self, _: Point) -> Option<Message> {
        None
    }
    fn drag(&self, _: usize, _: usize) -> Option<DragPayload> {
        None
    }
    fn scroll_background(&self) -> iced::Color {
        iced::Color::BLACK
    }
    fn scroll_bar_color(&self) -> iced::Color {
        iced::Color::WHITE
    }
}

fn missing_media_path() -> Result<(tempfile::TempDir, PathBuf), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("missing.mp4");
    Ok((dir, path))
}

fn seeded_tooltip_service(path: &Path) -> Arc<BrowserCardsService> {
    let service = Arc::new(BrowserCardsService::new());
    service.seed_test_details(
        path,
        kerframe_core::AssetMetadata {
            duration_us: 1_000_000,
            ..Default::default()
        },
        Some((100, 1)),
    );
    service.seed_full_preview(
        PreviewKey {
            path: path.to_path_buf(),
            source: 0,
            time: 0,
            fast: false,
            max_width: TOOLTIP_PREVIEW_MAX_WIDTH,
            max_height: TOOLTIP_PREVIEW_MAX_HEIGHT,
        },
        cards::test_picture(),
    );
    service
}

fn seed_tooltip_state(
    tree: &mut Tree,
    model: &TooltipModel<'_>,
    node: &layout::Node,
    base: Instant,
) {
    let state = tree.state.downcast_mut::<ListState>();
    let bounds = ListLayout::new(node.bounds(), model).content;
    state.epoch = 1;
    state.content_revision = 1;
    state.render.borrow_mut().visual_key = Some(VisualKey {
        revision: 1,
        cards_version: 0,
        hover: None,
        scroll_bits: 0.0_f32.to_bits(),
        width_bits: bounds.width.to_bits(),
        height_bits: bounds.height.to_bits(),
    });
    state.visible_dirty = false;
    state.visible_due = None;
    state.tooltip = Some(Tooltip {
        item: (0, 0),
        due: base,
        prefetch_due: base,
        point: Point::new(20.0, 10.0),
    });
    state.hover = Some((0, 0, 1));
}

#[test]
fn cached_tooltip_zone_change_keeps_row_debounces_exact_and_overlay_is_read_only()
-> Result<(), Box<dyn std::error::Error>> {
    let renderer = test_renderer()?;
    let app = test_app_with_project(Project::new(CanvasSettings::default()))?;
    let (_dir, path) = missing_media_path()?;
    let service = seeded_tooltip_service(&path);
    let model = TooltipModel {
        path,
        tokens: &app.tokens,
        visual: true,
    };
    let widget = CardListWidget::new(
        model.clone(),
        Arc::clone(&service),
        app.snapshot(),
        None,
        Arc::default(),
    );
    let mut element: Element<'_, Message> = widget.into();
    let mut tree = Tree::new(&element);
    let node = element.as_widget_mut().layout(
        &mut tree,
        &renderer,
        &layout::Limits::new(Size::ZERO, Size::new(300.0, 240.0)),
    );
    let base = Instant::now();
    seed_tooltip_state(&mut tree, &model, &node, base);
    let send_redraw = |element: &mut Element<'_, Message>, tree: &mut Tree, at: Instant| {
        let mut messages = Vec::new();
        let mut shell = Shell::new(&mut messages);
        let mut clipboard = iced::advanced::clipboard::Null;
        element.as_widget_mut().update(
            tree,
            &iced::Event::Window(iced::window::Event::RedrawRequested(at)),
            Layout::new(&node),
            iced::mouse::Cursor::Unavailable,
            &renderer,
            &mut clipboard,
            &mut shell,
            &node.bounds(),
        );
    };
    assert!(!service.take_wake(), "initial wake");
    send_redraw(&mut element, &mut tree, base + TOOLTIP_PREFETCH_DELAY);
    assert!(!service.take_wake(), "after initial prefetch redraw");
    {
        let state = tree.state.downcast_ref::<ListState>();
        assert!(state.displayed_picture.is_some());
        assert!(state.tooltip_request.is_none());
        assert_eq!(state.tooltip_preview_item, Some((0, 0)));
    }

    tree.state.downcast_mut::<ListState>().hover = Some((0, 0, 16));
    let moved = base + TOOLTIP_PREFETCH_DELAY + Duration::from_millis(1);
    send_redraw(&mut element, &mut tree, moved);
    assert!(!service.take_wake(), "after moved redraw");
    {
        let state = tree.state.downcast_ref::<ListState>();
        assert_eq!(state.tooltip_preview_item, Some((0, 0)));
        assert!(
            state.displayed_picture.is_some(),
            "cached picture stays displayed until the replacement arrives"
        );
        let flight = state.tooltip_pacer.in_flight_key().ok_or("missing fast")?;
        assert!(
            flight.fast,
            "zone movement sends a throttled fast decode first"
        );
        assert_eq!(flight.max_width, PREVIEW_FAST_MAX_WIDTH);
    }

    send_redraw(
        &mut element,
        &mut tree,
        moved + TOOLTIP_HIGH_RES_DEBOUNCE + Duration::from_millis(1),
    );
    assert!(!service.take_wake(), "after debounce redraw");
    {
        let state = tree.state.downcast_ref::<ListState>();
        let flight = state.tooltip_pacer.in_flight_key().ok_or("missing exact")?;
        assert!(
            !flight.fast,
            "after the debounce window the exact high-res frame is requested"
        );
        assert_eq!(flight.max_width, TOOLTIP_PREVIEW_MAX_WIDTH);
        assert!(state.displayed_picture.is_some());
    }
    Ok(())
}

#[test]
fn overlay_does_not_wake_cards_service() -> Result<(), Box<dyn std::error::Error>> {
    let renderer = test_renderer()?;
    let app = test_app_with_project(Project::new(CanvasSettings::default()))?;
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("missing.mp4");
    let service = Arc::new(BrowserCardsService::new());
    service.seed_test_details(
        &path,
        kerframe_core::AssetMetadata {
            duration_us: 1_000_000,
            ..Default::default()
        },
        Some((100, 1)),
    );
    let widget = CardListWidget::new(
        TooltipModel {
            path,
            tokens: &app.tokens,
            visual: false,
        },
        Arc::clone(&service),
        app.snapshot(),
        None,
        Arc::default(),
    );
    let mut element: Element<'_, Message> = widget.into();
    let mut tree = Tree::new(&element);
    let node = element.as_widget_mut().layout(
        &mut tree,
        &renderer,
        &layout::Limits::new(Size::ZERO, Size::new(300.0, 240.0)),
    );
    let base = Instant::now();
    {
        let state = tree.state.downcast_mut::<ListState>();
        state.content_revision = 1;
        state.hover = Some((0, 0, 0));
        state.tooltip = Some(Tooltip {
            item: (0, 0),
            due: base,
            prefetch_due: base,
            point: Point::new(20.0, 10.0),
        });
    }
    {
        let mut messages = Vec::new();
        let mut shell = Shell::new(&mut messages);
        let mut clipboard = iced::advanced::clipboard::Null;
        element.as_widget_mut().update(
            &mut tree,
            &iced::Event::Window(iced::window::Event::RedrawRequested(base)),
            Layout::new(&node),
            iced::mouse::Cursor::Unavailable,
            &renderer,
            &mut clipboard,
            &mut shell,
            &node.bounds(),
        );
    }
    assert!(
        !service.take_wake(),
        "prefetch scheduling must not wake the service"
    );
    let _ = element.as_widget_mut().overlay(
        &mut tree,
        Layout::new(&node),
        &renderer,
        &node.bounds(),
        Vector::ZERO,
    );
    assert!(
        !service.take_wake(),
        "overlay must stay read-only and never wake the application"
    );
    Ok(())
}

#[test]
fn stable_item_and_primitive() {
    let now = Instant::now();
    let tip = Tooltip::moved(None, (1, 0), Point::ORIGIN, now);
    let moved = Tooltip::moved(
        Some(tip),
        (1, 0),
        Point::new(1., 0.),
        now + Duration::from_secs(1),
    );
    assert_eq!(tip.due, moved.due);
    let mut state = RenderCache::default();
    let id = state.tooltip_primitive.slot_id();
    state
        .tooltip_primitive
        .replace_contents(BrowserFilmstripPrimitive::new(vec![], None));
    assert_eq!(id, state.tooltip_primitive.clone().slot_id());
}
struct TestModel {
    rows: usize,
    row_height: f32,
    revision: u64,
}

impl CardListModel for TestModel {
    fn scroll_epoch(&self) -> u64 {
        1
    }
    fn model_revision(&self) -> u64 {
        self.revision
    }
    fn row_count(&self) -> usize {
        self.rows
    }
    fn row_top(&self, row: usize, _width: f32) -> f32 {
        row as f32 * self.row_height
    }
    fn row_height(&self, _row: usize, _width: f32) -> f32 {
        self.row_height
    }
    fn total_height(&self, _width: f32) -> f32 {
        self.rows as f32 * self.row_height
    }
    fn row_at(&self, y: f32, _width: f32) -> Option<usize> {
        if y < 0.0 {
            return None;
        }
        let row = (y / self.row_height).floor() as usize;
        (row < self.rows).then_some(row)
    }
    fn cell_count(&self, _row: usize) -> usize {
        1
    }
    fn cell_at(&self, _row: usize, _x: f32, width: f32) -> Option<(usize, Rectangle)> {
        Some((
            0,
            Rectangle {
                x: 0.0,
                y: 0.0,
                width,
                height: self.row_height,
            },
        ))
    }
    fn cell_visual(&self, _row: usize, _col: usize) -> bool {
        false
    }
    fn cell_inspectable(&self, _row: usize, _col: usize) -> bool {
        false
    }
    fn cell_ref(&self, _row: usize, _col: usize) -> Option<CardRef> {
        None
    }
    fn thumb_rect(&self, _row: usize, _col: usize, _width: f32) -> Option<Rectangle> {
        None
    }
    fn draw_row(
        &self,
        _frame: &mut canvas::Frame,
        _row: usize,
        _row_top: f32,
        _width: f32,
        _hover: Option<(usize, u8)>,
    ) {
    }
    fn activate(&self, _row: usize, _col: usize, _double: bool, _point: Point) -> Option<Message> {
        None
    }
    fn right_click(&self, _row: usize, _col: usize, _point: Point) -> Option<Message> {
        None
    }
    fn empty_right_click(&self, _point: Point) -> Option<Message> {
        None
    }
    fn drag(&self, _row: usize, _col: usize) -> Option<DragPayload> {
        None
    }
    fn scroll_background(&self) -> iced::Color {
        iced::Color::BLACK
    }
    fn scroll_bar_color(&self) -> iced::Color {
        iced::Color::WHITE
    }
}

struct TestListHarness<'a> {
    element: Element<'a, Message>,
    tree: Tree,
    node: layout::Node,
    bounds: Rectangle,
}

impl<'a> TestListHarness<'a> {
    fn new(app: &'a App, renderer: &iced::Renderer, model: impl CardListModel + 'a) -> Self {
        let widget = CardListWidget::new(
            model,
            Arc::new(BrowserCardsService::new()),
            app.snapshot(),
            None,
            Arc::default(),
        );
        let mut element: Element<'a, Message> = widget.into();
        let mut tree = Tree::new(&element);
        let node = element.as_widget_mut().layout(
            &mut tree,
            renderer,
            &layout::Limits::new(Size::ZERO, Size::new(300.0, 240.0)),
        );
        let bounds = node.bounds();
        Self {
            element,
            tree,
            node,
            bounds,
        }
    }

    fn send(
        &mut self,
        renderer: &iced::Renderer,
        event: &iced::Event,
        cursor: iced::mouse::Cursor,
    ) -> Vec<Message> {
        let mut messages = Vec::new();
        let mut shell = Shell::new(&mut messages);
        let mut clipboard = iced::advanced::clipboard::Null;
        self.element.as_widget_mut().update(
            &mut self.tree,
            event,
            Layout::new(&self.node),
            cursor,
            renderer,
            &mut clipboard,
            &mut shell,
            &self.bounds,
        );
        messages
    }
}

#[test]
fn draw_updates_scroll_without_redraw_event() -> Result<(), Box<dyn std::error::Error>> {
    let mut renderer = test_renderer()?;
    let app = test_app_with_project(Project::new(CanvasSettings::default()))?;
    let widget = CardListWidget::new(
        TestModel {
            rows: 100,
            row_height: 24.,
            revision: 1,
        },
        Arc::new(BrowserCardsService::new()),
        app.snapshot(),
        None,
        Arc::default(),
    );
    let mut element: Element<'_, Message> = widget.into();
    let mut tree = Tree::new(&element);
    let node = element.as_widget_mut().layout(
        &mut tree,
        &renderer,
        &layout::Limits::new(Size::ZERO, Size::new(300., 240.)),
    );
    for scroll in [0., 73.] {
        tree.state.downcast_mut::<ListState>().scroll = scroll;
        element.as_widget().draw(
            &tree,
            &mut renderer,
            &Theme::Dark,
            &Default::default(),
            Layout::new(&node),
            iced::mouse::Cursor::Unavailable,
            &node.bounds(),
        );
        let state = tree.state.downcast_ref::<ListState>();
        assert_eq!(
            state
                .render
                .borrow()
                .visual_key
                .ok_or("missing visual key")?
                .scroll_bits,
            scroll.to_bits()
        );
    }
    Ok(())
}
#[test]
fn wheel_scrolling_and_4000_cursor_moves_stay_local() -> Result<(), Box<dyn std::error::Error>> {
    let mut renderer = test_renderer()?;
    let app = test_app_with_project(Project::new(CanvasSettings::default()))?;
    let model = TestModel {
        rows: 1000,
        row_height: 24.0,
        revision: 1,
    };
    let mut harness = TestListHarness::new(&app, &renderer, model);
    {
        let style = iced::advanced::renderer::Style::default();
        harness.element.as_widget().draw(
            &harness.tree,
            &mut renderer,
            &Theme::Dark,
            &style,
            Layout::new(&harness.node),
            iced::mouse::Cursor::Unavailable,
            &harness.bounds,
        );
    }
    let cursor = iced::mouse::Cursor::Available(Point::new(20.0, 20.0));
    let messages = harness.send(
        &renderer,
        &iced::Event::Mouse(iced::mouse::Event::WheelScrolled {
            delta: iced::mouse::ScrollDelta::Lines { x: 0.0, y: -2.0 },
        }),
        cursor,
    );
    assert!(messages.is_empty());
    let scrolled = harness.tree.state.downcast_ref::<ListState>().scroll;
    assert_eq!(scrolled, 120.);
    assert!(
        harness
            .tree
            .state
            .downcast_ref::<ListState>()
            .pending_cursor
            .is_none()
    );
    let mut all_messages = Vec::new();
    for index in 0..4000u32 {
        let x = 10.0 + (index % 8) as f32;
        let y = 10.0 + ((index / 8) % 8) as f32;
        let cursor = iced::mouse::Cursor::Available(Point::new(x, y));
        all_messages.extend(harness.send(
            &renderer,
            &iced::Event::Mouse(iced::mouse::Event::CursorMoved {
                position: Point::new(x, y),
            }),
            cursor,
        ));
    }
    assert!(
        all_messages.is_empty(),
        "cursor motion must not publish App messages"
    );
    let after = harness.tree.state.downcast_ref::<ListState>().scroll;
    assert!((after - scrolled).abs() < f32::EPSILON);
    let messages = harness.send(
        &renderer,
        &iced::Event::Window(iced::window::Event::RedrawRequested(Instant::now())),
        cursor,
    );
    assert!(messages.is_empty());
    let after_redraw = harness.tree.state.downcast_ref::<ListState>().scroll;
    assert!((after_redraw - scrolled).abs() < f32::EPSILON);
    Ok(())
}

#[test]
fn scrollbar_grab_drag_releases_and_updates_scroll() -> Result<(), Box<dyn std::error::Error>> {
    let renderer = test_renderer()?;
    let app = test_app_with_project(Project::new(CanvasSettings::default()))?;
    let model = TestModel {
        rows: 1000,
        row_height: 24.0,
        revision: 1,
    };
    let mut harness = TestListHarness::new(&app, &renderer, model);
    let point = Point::new(harness.bounds.width - 4., harness.bounds.height * 0.75);
    let cursor = iced::mouse::Cursor::Available(point);
    let messages = harness.send(
        &renderer,
        &iced::Event::Mouse(iced::mouse::Event::ButtonPressed(iced::mouse::Button::Left)),
        cursor,
    );
    assert!(messages.is_empty());
    assert!(
        harness
            .tree
            .state
            .downcast_ref::<ListState>()
            .grab
            .is_some()
    );
    let top = Point::new(point.x, 0.);
    let messages = harness.send(
        &renderer,
        &iced::Event::Mouse(iced::mouse::Event::CursorMoved { position: top }),
        iced::mouse::Cursor::Available(top),
    );
    assert!(messages.is_empty());
    assert_eq!(harness.tree.state.downcast_ref::<ListState>().scroll, 0.);
    let messages = harness.send(
        &renderer,
        &iced::Event::Mouse(iced::mouse::Event::ButtonReleased(
            iced::mouse::Button::Left,
        )),
        cursor,
    );
    assert!(messages.is_empty());
    assert!(
        harness
            .tree
            .state
            .downcast_ref::<ListState>()
            .grab
            .is_none()
    );
    Ok(())
}

#[test]
fn drag_overlay_only_redraws_on_cursor_moves_and_outside_cursor_stays_idle()
-> Result<(), Box<dyn std::error::Error>> {
    use iced::widget::canvas::Program as _;
    use kerframe_core::AssetId;
    let renderer = test_renderer()?;
    let app = test_app_with_project(Project::new(CanvasSettings::default()))?;
    app.browser
        .drag
        .store(Some(Arc::new(DragPayload::Asset(AssetId::from("asset")))));
    let overlay = DragOverlay {
        cursor_tracker: Arc::clone(&app.cursor_tracker),
        drag: app.browser.drag_handle(),
        tokens: &app.tokens,
    };
    let bounds = Rectangle {
        x: 0.0,
        y: 0.0,
        width: 300.0,
        height: 240.0,
    };
    let cursor = iced::mouse::Cursor::Available(Point::new(20.0, 20.0));
    let mut state = ();
    assert!(
        overlay
            .update(
                &mut state,
                &iced::Event::Window(iced::window::Event::RedrawRequested(Instant::now())),
                bounds,
                cursor,
            )
            .is_none(),
        "redraw requests must not schedule another redraw while dragging"
    );
    assert!(
        overlay
            .update(
                &mut state,
                &iced::Event::Mouse(iced::mouse::Event::CursorMoved {
                    position: Point::new(20.0, 20.0),
                }),
                bounds,
                cursor,
            )
            .is_some()
    );

    let widget = CardListWidget::new(
        TestModel {
            rows: 100,
            row_height: 24.0,
            revision: 1,
        },
        Arc::new(BrowserCardsService::new()),
        app.snapshot(),
        None,
        Arc::default(),
    );
    let mut element: Element<'_, Message> = widget.into();
    let mut tree = Tree::new(&element);
    let node = element.as_widget_mut().layout(
        &mut tree,
        &renderer,
        &layout::Limits::new(Size::ZERO, Size::new(300.0, 240.0)),
    );
    let bounds = node.bounds();
    let mut clipboard = iced::advanced::clipboard::Null;
    let mut messages = Vec::new();
    let outside = iced::mouse::Cursor::Available(Point::new(-20.0, -20.0));
    let mut shell = Shell::new(&mut messages);
    element.as_widget_mut().update(
        &mut tree,
        &iced::Event::Mouse(iced::mouse::Event::CursorMoved {
            position: Point::new(-20.0, -20.0),
        }),
        Layout::new(&node),
        outside,
        &renderer,
        &mut clipboard,
        &mut shell,
        &bounds,
    );
    assert_eq!(shell.redraw_request(), iced::window::RedrawRequest::Wait);
    assert!(messages.is_empty());
    Ok(())
}

#[test]
fn grid_textures_leave_the_scrollbar_visible() -> Result<(), Box<dyn std::error::Error>> {
    use iced::advanced::renderer::Headless;
    let Some(mut renderer) = pollster::block_on(iced::Renderer::new(
        fonts::GEIST,
        iced::Pixels(16.),
        Some("wgpu"),
    )) else {
        return Ok(());
    };
    let app = test_app_with_project(Project::new(CanvasSettings::default()))?;
    let dir = tempfile::tempdir()?;
    for index in 0..20 {
        std::fs::write(dir.path().join(format!("{index}.mp4")), [])?;
    }
    let snapshot = directory::scan_arc(dir.path(), &app.browser.generation, 0)?;
    let cards = Arc::new(BrowserCardsService::new());
    let model = ExplorerListModel {
        cards: Arc::clone(&cards),
        snapshot,
        indices: (0..20).collect(),
        selected_index: None,
        expanded: false,
        epoch: 1,
        content_revision: 1,
        tokens: &app.tokens,
        view: ViewMode::Grid,
        columns: 2,
        row_height: 30.,
    };
    cards.seed_test_cover(&model.cell_ref(0, 1).ok_or("last cell")?);
    let mut widget = CardListWidget::new(model, cards, app.snapshot(), None, Arc::default());
    let view: &dyn Widget<Message, Theme, iced::Renderer> = &widget;
    let mut tree = Tree::new(view);
    let node = widget.layout(
        &mut tree,
        &renderer,
        &layout::Limits::new(Size::ZERO, Size::new(280., 240.)),
    );
    renderer.reset(node.bounds());
    widget.draw(
        &tree,
        &mut renderer,
        &Theme::Dark,
        &Default::default(),
        Layout::new(&node),
        iced::mouse::Cursor::Unavailable,
        &node.bounds(),
    );
    let state = tree.state.downcast_ref::<ListState>();
    assert!(state.render.borrow().primitive.has_tiles());
    let data = renderer.screenshot(Size::new(280, 240), 1.0, iced::Color::BLACK);
    let pixel = |x: usize, y: usize| &data[4 * (y * 280 + x)..][..4];
    let thumb = pixel(275, 2);
    assert_ne!(thumb, pixel(275, 220));
    assert_ne!(pixel(225, 15), thumb);
    for y in 5..20 {
        assert_eq!(pixel(274, y), thumb);
        assert_eq!(pixel(275, y), thumb);
    }
    Ok(())
}
