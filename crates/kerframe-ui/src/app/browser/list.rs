//! Virtualized card list widget shared by Explorer and the Media Pool.
//!
//! One custom widget owns scroll state, hover scrubbing and pointer gestures, paints rows via a
//! single Canvas geometry pass and uploads all visible thumbnails through one
//! `FilmstripPrimitive` backed by the browser's dedicated atlas.

use super::cards::{BrowserCardsService, CardRef, Priority};
use super::*;
use crate::app::browser::directory::DirSnapshot;
use crate::gpu_primitives::BrowserFilmstripPrimitive;
use crate::style;
use crate::theme::ThemeTokens;
use iced::advanced::graphics::geometry::Renderer as GeometryRenderer;
use iced::advanced::layout::{self, Layout};
use iced::advanced::widget::{Tree, Widget, tree};
use iced::advanced::{Clipboard, Renderer as _, Shell};
use iced::widget::canvas;
use iced::{Element, Length, Point, Rectangle, Size, Theme, Vector};
use iced_wgpu::primitive::Renderer as PrimitiveRenderer;
use std::sync::Arc;
use std::time::{Duration, Instant};

const DRAG_THRESHOLD: f32 = 6.0;
const DOUBLE_CLICK_WINDOW: Duration = Duration::from_millis(450);
const WHEEL_LINE_PX: f32 = 54.0;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DragPayload {
    Path(PathBuf),
    Asset(AssetId),
}

pub(crate) type DragSlot = Arc<ArcSwapOption<DragPayload>>;

pub(crate) trait CardListModel {
    fn scroll_epoch(&self) -> u64;
    fn content_revision(&self) -> u64;
    /// Revision of everything that affects painted row geometry (selection, theme, expansion).
    fn draw_revision(&self) -> u64 {
        self.content_revision()
    }
    fn row_count(&self) -> usize;
    fn row_top(&self, row: usize) -> f32;
    fn row_height(&self, row: usize) -> f32;
    fn total_height(&self) -> f32;
    fn row_at(&self, y: f32) -> Option<usize>;
    fn cell_count(&self, row: usize) -> usize;
    fn cell_at(&self, row: usize, x: f32, width: f32) -> Option<(usize, Rectangle)>;
    fn cell_visual(&self, row: usize, col: usize) -> bool;
    fn cell_ref(&self, row: usize, col: usize) -> Option<CardRef>;
    fn thumb_rect(&self, row: usize, col: usize, width: f32) -> Option<Rectangle>;
    fn draw_row(
        &self,
        frame: &mut canvas::Frame,
        row: usize,
        row_top: f32,
        width: f32,
        hover: Option<(usize, u8)>,
    );
    fn activate(&self, row: usize, col: usize, double: bool, point: Point) -> Option<Message>;
    fn right_click(&self, row: usize, col: usize, point: Point) -> Option<Message>;
    fn empty_right_click(&self, point: Point) -> Option<Message>;
    fn drag(&self, row: usize, col: usize) -> Option<DragPayload>;
    fn scroll_background(&self) -> iced::Color;
    fn scroll_bar_color(&self) -> iced::Color;
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct VisualKey {
    revision: u64,
    cards_version: u64,
    hover: Option<(usize, usize, u8)>,
    scroll_bits: u32,
    width_bits: u32,
    height_bits: u32,
}

struct ListState {
    scroll: f32,
    epoch: u64,
    content_revision: u64,
    hover: Option<(usize, usize, u8)>,
    primitive: BrowserFilmstripPrimitive,
    geometry_cache: canvas::Cache,
    visual_key: Option<VisualKey>,
    pending_cursor: Option<Option<Point>>,
    visible_due: Option<Instant>,
    visible_dirty: bool,
    press: Option<PressState>,
    dragging: bool,
    last_drag: Option<DragPayload>,
    last_click: Option<(Instant, usize, usize)>,
}

impl Default for ListState {
    fn default() -> Self {
        Self {
            scroll: 0.0,
            epoch: u64::MAX,
            content_revision: u64::MAX,
            hover: None,
            primitive: BrowserFilmstripPrimitive::new(Vec::new(), None),
            geometry_cache: canvas::Cache::new(),
            visual_key: None,
            pending_cursor: None,
            visible_due: None,
            visible_dirty: true,
            press: None,
            dragging: false,
            last_drag: None,
            last_click: None,
        }
    }
}

struct PressState {
    origin: Point,
    row: usize,
    col: usize,
    drag: Option<DragPayload>,
}

pub(crate) struct CardListWidget<'a, M> {
    model: M,
    service: Arc<BrowserCardsService>,
    project: Arc<ProjectSnapshot>,
    project_dir: Option<PathBuf>,
    drag_slot: DragSlot,
    width: Length,
    height: Length,
    _message: std::marker::PhantomData<&'a Message>,
}

impl<'a, M> CardListWidget<'a, M> {
    pub(crate) fn new(
        model: M,
        service: Arc<BrowserCardsService>,
        project: Arc<ProjectSnapshot>,
        project_dir: Option<PathBuf>,
        drag_slot: DragSlot,
    ) -> Self {
        Self {
            model,
            service,
            project,
            project_dir,
            drag_slot,
            width: Fill,
            height: Fill,
            _message: std::marker::PhantomData,
        }
    }
}

impl<'a, M: CardListModel + 'a> From<CardListWidget<'a, M>> for Element<'a, Message> {
    fn from(widget: CardListWidget<'a, M>) -> Self {
        Element::new(widget)
    }
}

fn max_scroll<M: CardListModel>(model: &M, height: f32) -> f32 {
    (model.total_height() - height).max(0.0)
}

fn scroll_offset<M: CardListModel>(model: &M, state: &mut ListState, height: f32) {
    let epoch = model.scroll_epoch();
    if state.epoch != epoch {
        state.epoch = epoch;
        state.scroll = 0.0;
        state.hover = None;
        state.press = None;
        state.dragging = false;
        state.visible_due = None;
        state.visible_dirty = true;
    }
    let max = max_scroll(model, height);
    if !state.scroll.is_finite() {
        state.scroll = 0.0;
    }
    state.scroll = state.scroll.clamp(0.0, max);
}

fn visible_range<M: CardListModel>(model: &M, scroll: f32, height: f32) -> Option<(usize, usize)> {
    if model.row_count() == 0 || height <= 0.0 {
        return None;
    }
    let start = model
        .row_at(scroll.max(0.0))
        .unwrap_or(0)
        .min(model.row_count().saturating_sub(1));
    let mut end = start;
    let bottom = scroll + height;
    while end < model.row_count() {
        let top = model.row_top(end);
        if top > bottom {
            break;
        }
        end += 1;
        if model.row_height(end.saturating_sub(1)) <= 0.0 {
            break;
        }
    }
    (end > start).then_some((start, end))
}

fn local_point(bounds: Rectangle, pos: Point) -> Point {
    Point::new(pos.x - bounds.x, pos.y - bounds.y)
}

fn hover_at<M: CardListModel>(
    model: &M,
    state: &ListState,
    bounds: Rectangle,
    pos: Point,
) -> Option<(usize, usize, u8)> {
    let local = local_point(bounds, pos);
    let content_y = local.y + state.scroll;
    let row = model.row_at(content_y)?;
    let (col, rect) = model.cell_at(row, local.x, bounds.width)?;
    if !model.cell_visual(row, col) {
        return Some((row, col, 0));
    }
    let zone = if rect.width <= 0.0 {
        0
    } else {
        let relative = ((local.x - rect.x) / rect.width).clamp(0.0, 0.999_9);
        (1 + (relative * 32.0) as u8).min(32)
    };
    Some((row, col, zone))
}

fn ndc_rect(rect: Rectangle, scroll: f32, bounds: Rectangle) -> [f32; 4] {
    if bounds.width <= 0.0 || bounds.height <= 0.0 {
        return [0.0; 4];
    }
    let x0 = (rect.x / bounds.width) * 2.0 - 1.0;
    let x1 = ((rect.x + rect.width) / bounds.width) * 2.0 - 1.0;
    let top = rect.y - scroll;
    let y0 = 1.0 - (top / bounds.height) * 2.0;
    let y1 = 1.0 - ((top + rect.height) / bounds.height) * 2.0;
    [x0, y0, x1, y1]
}

impl<M: CardListModel> CardListWidget<'_, M> {
    fn rebuild_primitive(&self, state: &mut ListState, bounds: Rectangle) {
        if bounds.width < 1.0 || bounds.height < 1.0 {
            state.primitive = BrowserFilmstripPrimitive::new(Vec::new(), None);
            return;
        }
        let mut placements = Vec::new();
        if let Some((start, end)) = visible_range(&self.model, state.scroll, bounds.height) {
            for row in start..end {
                for col in 0..self.model.cell_count(row) {
                    let Some(thumb) = self.model.thumb_rect(row, col, bounds.width) else {
                        continue;
                    };
                    let Some(card) = self.model.cell_ref(row, col) else {
                        continue;
                    };
                    let zone = state
                        .hover
                        .filter(|(hover_row, hover_col, zone)| {
                            *hover_row == row && *hover_col == col && *zone > 0
                        })
                        .map_or(0, |(_, _, zone)| zone);
                    let local = Rectangle {
                        x: thumb.x,
                        y: thumb.y + self.model.row_top(row) - state.scroll,
                        width: thumb.width,
                        height: thumb.height,
                    };
                    placements.push((card, zone, ndc_rect(local, 0.0, bounds)));
                }
            }
        }
        state.primitive = self.service.build_primitive_for_visible(&placements);
    }

    fn queue_visible(&self, state: &mut ListState, bounds: Rectangle) {
        let Some((start, end)) = visible_range(&self.model, state.scroll, bounds.height) else {
            return;
        };
        for row in start..end {
            for col in 0..self.model.cell_count(row) {
                if !self.model.cell_visual(row, col) {
                    continue;
                }
                let Some(card) = self.model.cell_ref(row, col) else {
                    continue;
                };
                self.service.request(
                    card,
                    Arc::clone(&self.project),
                    self.project_dir.clone(),
                    0,
                    Priority::Visible,
                );
            }
        }
    }

    fn request_hover(&self, state: &mut ListState, old_hover: Option<(usize, usize, u8)>) {
        let new_hover = state.hover;
        if old_hover == new_hover {
            return;
        }
        match new_hover {
            Some((row, col, zone)) if zone > 0 && self.model.cell_visual(row, col) => {
                if let Some(card) = self.model.cell_ref(row, col) {
                    self.service.request(
                        card,
                        Arc::clone(&self.project),
                        self.project_dir.clone(),
                        zone,
                        Priority::Hover,
                    );
                }
            }
            _ => {
                self.service.clear_hover();
                state.visible_dirty = true;
                state.visible_due = None;
            }
        }
    }
}

impl<'a, M: CardListModel + 'a> Widget<Message, Theme, iced::Renderer> for CardListWidget<'a, M> {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<ListState>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(ListState::default())
    }

    fn size(&self) -> Size<Length> {
        Size {
            width: self.width,
            height: self.height,
        }
    }

    fn layout(
        &mut self,
        _tree: &mut Tree,
        _renderer: &iced::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        layout::atomic(limits, self.width, self.height)
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &iced::Event,
        layout: Layout<'_>,
        cursor: iced::mouse::Cursor,
        _renderer: &iced::Renderer,
        _clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        _viewport: &Rectangle,
    ) {
        let bounds = layout.bounds();
        if bounds.width < 1.0 || bounds.height < 1.0 {
            return;
        }
        let state = tree.state.downcast_mut::<ListState>();
        let pos = cursor.position();
        let inside = pos.is_some_and(|point| bounds.contains(point));
        scroll_offset(&self.model, state, bounds.height);
        let content_revision = self.model.content_revision();
        if state.content_revision != content_revision {
            state.content_revision = content_revision;
            state.visible_dirty = true;
            state.visible_due = None;
            if state.hover.take().is_some() {
                self.service.clear_hover();
            }
        }
        match event {
            iced::Event::Window(iced::window::Event::RedrawRequested(now)) => {
                if let Some(due) = state.visible_due {
                    if *now >= due {
                        state.visible_due = None;
                        state.visible_dirty = false;
                        self.queue_visible(state, bounds);
                    } else {
                        shell.request_redraw_at(due);
                    }
                } else if state.visible_dirty {
                    let due = *now + BrowserCardsService::visible_debounce();
                    state.visible_due = Some(due);
                    state.visible_dirty = false;
                    shell.request_redraw_at(due);
                }
                if let Some(pending) = state.pending_cursor.take() {
                    if let Some(point) = pending {
                        let started_drag = if let Some(press) = state.press.as_ref()
                            && !state.dragging
                            && press.origin.distance(point) >= DRAG_THRESHOLD
                            && let Some(payload) = press.drag.clone()
                        {
                            state.last_drag = Some(payload.clone());
                            self.drag_slot.store(Some(Arc::new(payload)));
                            state.dragging = true;
                            state.press = None;
                            state.hover = None;
                            self.service.clear_hover();
                            true
                        } else {
                            false
                        };
                        if !started_drag && !state.dragging && self.drag_slot.load().is_none() {
                            let hover = if bounds.contains(point) {
                                hover_at(&self.model, state, bounds, point)
                            } else {
                                None
                            };
                            if hover != state.hover {
                                let old = state.hover;
                                state.hover = hover;
                                self.request_hover(state, old);
                            }
                        }
                    } else if !state.dragging
                        && self.drag_slot.load().is_none()
                        && let Some(old) = state.hover.take()
                    {
                        self.request_hover(state, Some(old));
                    }
                }
                let key = VisualKey {
                    revision: self.model.draw_revision(),
                    cards_version: self.service.version(),
                    hover: state.hover,
                    scroll_bits: state.scroll.to_bits(),
                    width_bits: bounds.width.to_bits(),
                    height_bits: bounds.height.to_bits(),
                };
                if state.visual_key != Some(key) {
                    state.visual_key = Some(key);
                    state.geometry_cache.clear();
                    self.rebuild_primitive(state, bounds);
                }
            }
            iced::Event::Mouse(iced::mouse::Event::CursorMoved { .. }) => {
                let pos = cursor.position();
                let inside = pos.is_some_and(|point| bounds.contains(point));
                if inside || state.hover.is_some() || state.press.is_some() {
                    state.pending_cursor = Some(pos);
                    if inside {
                        shell.capture_event();
                    }
                    shell.request_redraw();
                }
            }
            iced::Event::Mouse(iced::mouse::Event::CursorLeft) => {
                if state.hover.is_some() || state.press.is_some() {
                    state.pending_cursor = Some(None);
                    shell.request_redraw();
                }
            }
            iced::Event::Mouse(iced::mouse::Event::WheelScrolled { delta }) => {
                let Some(point) = cursor.position() else {
                    return;
                };
                if !bounds.contains(point) {
                    return;
                }
                let dy = match delta {
                    iced::mouse::ScrollDelta::Lines { y, .. } => *y * WHEEL_LINE_PX,
                    iced::mouse::ScrollDelta::Pixels { y, .. } => *y,
                };
                let old = state.scroll;
                let max = max_scroll(&self.model, bounds.height);
                state.scroll = (state.scroll - dy).clamp(0.0, max);
                if state.scroll != old {
                    state.visible_dirty = true;
                    state.visible_due = None;
                    state.pending_cursor = Some(Some(point));
                    shell.request_redraw();
                }
                shell.capture_event();
            }
            iced::Event::Mouse(iced::mouse::Event::ButtonPressed(iced::mouse::Button::Left)) => {
                if state.dragging || !inside {
                    return;
                }
                let Some(point) = pos else {
                    return;
                };
                let local = local_point(bounds, point);
                let content_y = local.y + state.scroll;
                if let Some(row) = self.model.row_at(content_y)
                    && let Some((col, _)) = self.model.cell_at(row, local.x, bounds.width)
                {
                    state.press = Some(PressState {
                        origin: point,
                        row,
                        col,
                        drag: self.model.drag(row, col),
                    });
                    shell.capture_event();
                }
            }
            iced::Event::Mouse(iced::mouse::Event::ButtonPressed(iced::mouse::Button::Right)) => {
                if let Some(point) = pos
                    && inside
                {
                    let local = local_point(bounds, point);
                    let content_y = local.y + state.scroll;
                    let message = self
                        .model
                        .row_at(content_y)
                        .and_then(|row| {
                            self.model
                                .cell_at(row, local.x, bounds.width)
                                .and_then(|(col, _)| self.model.right_click(row, col, point))
                        })
                        .or_else(|| self.model.empty_right_click(point));
                    if let Some(message) = message {
                        shell.publish(message);
                        shell.capture_event();
                    }
                }
            }
            iced::Event::Mouse(iced::mouse::Event::ButtonReleased(iced::mouse::Button::Left)) => {
                if state.dragging {
                    state.dragging = false;
                    state.press = None;
                    state.last_drag = None;
                    if inside {
                        // Release over the list cancels the drag; outside targets are handled
                        // by DropTarget and the global DragEnded subscription.
                        self.drag_slot.store(None);
                    }
                    shell.request_redraw();
                    return;
                }
                let Some(press) = state.press.take() else {
                    return;
                };
                if !inside {
                    return;
                }
                let Some(point) = pos else {
                    return;
                };
                let local = local_point(bounds, point);
                let content_y = local.y + state.scroll;
                let Some(row) = self.model.row_at(content_y) else {
                    return;
                };
                let Some((col, _)) = self.model.cell_at(row, local.x, bounds.width) else {
                    return;
                };
                if row != press.row || col != press.col {
                    return;
                }
                let now = Instant::now();
                let double = state.last_click.is_some_and(|(at, last_row, last_col)| {
                    now.saturating_duration_since(at) < DOUBLE_CLICK_WINDOW
                        && last_row == row
                        && last_col == col
                });
                state.last_click = if double { None } else { Some((now, row, col)) };
                if let Some(message) = self.model.activate(row, col, double, point) {
                    shell.publish(message);
                }
                shell.capture_event();
            }
            iced::Event::Window(iced::window::Event::Unfocused)
            | iced::Event::Keyboard(iced::keyboard::Event::KeyPressed {
                key: iced::keyboard::Key::Named(iced::keyboard::key::Named::Escape),
                ..
            }) => {
                if state.dragging {
                    self.drag_slot.store(None);
                    state.dragging = false;
                    state.last_drag = None;
                }
                state.press = None;
                if state.hover.take().is_some() {
                    self.service.clear_hover();
                    shell.request_redraw();
                }
            }
            _ => {}
        }
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: iced::mouse::Cursor,
        _viewport: &Rectangle,
        _renderer: &iced::Renderer,
    ) -> iced::mouse::Interaction {
        let bounds = layout.bounds();
        let state = tree.state.downcast_ref::<ListState>();
        if state
            .press
            .as_ref()
            .is_some_and(|press| press.drag.is_some())
            && cursor
                .position()
                .is_some_and(|point| bounds.contains(point))
        {
            return iced::mouse::Interaction::Grab;
        }
        if cursor
            .position()
            .is_some_and(|point| bounds.contains(point))
        {
            iced::mouse::Interaction::Pointer
        } else {
            iced::mouse::Interaction::None
        }
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut iced::Renderer,
        _theme: &Theme,
        _style: &iced::advanced::renderer::Style,
        layout: Layout<'_>,
        _cursor: iced::mouse::Cursor,
        viewport: &Rectangle,
    ) {
        let bounds = layout.bounds();
        if bounds.width < 1.0 || bounds.height < 1.0 {
            return;
        }
        let state = tree.state.downcast_ref::<ListState>();
        let geometry = state.geometry_cache.draw(renderer, bounds.size(), |frame| {
            frame.fill_rectangle(
                Point::ORIGIN,
                Size::new(bounds.width, bounds.height),
                self.model.scroll_background(),
            );
            if let Some((start, end)) = visible_range(&self.model, state.scroll, bounds.height) {
                for row in start..end {
                    let row_top = self.model.row_top(row) - state.scroll;
                    let hover = state
                        .hover
                        .filter(|(hover_row, _, _)| *hover_row == row)
                        .map(|(_, col, zone)| (col, zone));
                    self.model
                        .draw_row(frame, row, row_top, bounds.width, hover);
                }
            }
            let total = self.model.total_height();
            if total > bounds.height && bounds.height > 0.0 {
                let track_height = bounds.height;
                let thumb_height =
                    (bounds.height * (bounds.height / total)).clamp(18.0, track_height);
                let max = total - bounds.height;
                let thumb_y = if max > 0.0 {
                    (state.scroll / max) * (track_height - thumb_height)
                } else {
                    0.0
                };
                frame.fill_rectangle(
                    Point::new(bounds.width - 3.0, thumb_y),
                    Size::new(2.0, thumb_height),
                    self.model.scroll_bar_color(),
                );
            }
        });
        let clipped = bounds.intersection(viewport).unwrap_or(bounds);
        renderer.with_layer(clipped, |renderer| {
            renderer.with_translation(Vector::new(bounds.x, bounds.y), |renderer| {
                GeometryRenderer::draw_geometry(renderer, geometry);
            });
            PrimitiveRenderer::draw_primitive(renderer, bounds, state.primitive.clone());
        });
    }
}

/// Small helper used by list models to paint one text line clipped to `max_width`.
pub(crate) fn draw_text_line(
    frame: &mut canvas::Frame,
    text: &str,
    position: Point,
    max_width: f32,
    size: f32,
    font: iced::Font,
    color: iced::Color,
) {
    if max_width <= 4.0 || text.is_empty() {
        return;
    }
    let max_chars = ((max_width / (size * 0.58)).floor() as usize).max(1);
    let content = if text.chars().count() > max_chars {
        let mut out: String = text.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('…');
        out
    } else {
        text.to_owned()
    };
    let mut label = canvas::Text::from(content);
    label.position = position;
    label.size = size.into();
    label.font = font;
    label.color = color;
    frame.fill_text(label);
}

pub(crate) struct ExplorerListModel<'a> {
    pub snapshot: &'a Arc<DirSnapshot>,
    pub indices: &'a Arc<[u32]>,
    pub selected_index: Option<u32>,
    pub expanded: bool,
    pub epoch: u64,
    pub content_revision: u64,
    pub tokens: &'a ThemeTokens,
    pub row_height: f32,
}

impl ExplorerListModel<'_> {
    fn theme_fingerprint(&self) -> u64 {
        let ui = &self.tokens.ui;
        let mut hash = self.tokens.ui_scale.to_bits() as u64;
        for color in [
            ui.bg_panel,
            ui.bg_surface,
            ui.bg_hover,
            ui.bg_base,
            ui.accent,
            ui.text_primary,
            ui.text_secondary,
            ui.text_muted,
            ui.border_subtle,
            ui.border_strong,
        ] {
            let packed = (u32::from(color.r) << 24)
                | (u32::from(color.g) << 16)
                | (u32::from(color.b) << 8)
                | u32::from(color.a);
            hash = hash.rotate_left(7) ^ u64::from(packed);
        }
        hash
    }
}

impl CardListModel for ExplorerListModel<'_> {
    fn scroll_epoch(&self) -> u64 {
        self.epoch
    }

    fn content_revision(&self) -> u64 {
        self.content_revision
    }

    fn draw_revision(&self) -> u64 {
        let selected = u64::from(self.selected_index.unwrap_or(u32::MAX));
        self.content_revision
            .rotate_left(13)
            .wrapping_mul(0x9E37_79B9_7F4A_7C15)
            ^ selected.rotate_left(29)
            ^ u64::from(self.expanded).rotate_left(41)
            ^ self.theme_fingerprint()
            ^ (self.row_height.to_bits() as u64)
    }

    fn row_count(&self) -> usize {
        self.indices.len()
    }

    fn row_top(&self, row: usize) -> f32 {
        row as f32 * self.row_height
    }

    fn row_height(&self, _row: usize) -> f32 {
        self.row_height
    }

    fn total_height(&self) -> f32 {
        self.indices.len() as f32 * self.row_height
    }

    fn row_at(&self, y: f32) -> Option<usize> {
        if y < 0.0 || self.indices.is_empty() {
            return None;
        }
        let row = (y / self.row_height.max(1.0)).floor() as usize;
        (row < self.indices.len()).then_some(row)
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

    fn cell_visual(&self, row: usize, _col: usize) -> bool {
        let Some(&index) = self.indices.get(row) else {
            return false;
        };
        !self.snapshot.is_folder(index as usize) && self.snapshot.kind(index as usize).is_visual()
    }

    fn cell_ref(&self, row: usize, _col: usize) -> Option<CardRef> {
        let index = *self.indices.get(row)? as usize;
        if self.snapshot.is_folder(index) {
            return None;
        }
        let kind = self.snapshot.kind(index);
        if !kind.is_visual() {
            return None;
        }
        Some(CardRef::File {
            path: self.snapshot.path(index),
            visual: true,
        })
    }

    fn thumb_rect(&self, row: usize, col: usize, _width: f32) -> Option<Rectangle> {
        if col != 0 || !self.cell_visual(row, col) {
            return None;
        }
        let index = *self.indices.get(row)? as usize;
        if self.snapshot.is_folder(index) {
            return None;
        }
        let s = self.tokens.ui_scale;
        Some(Rectangle {
            x: 4.0 * s,
            y: (self.row_height - 31.5 * s) * 0.5,
            width: 56.0 * s,
            height: 31.5 * s,
        })
    }

    fn draw_row(
        &self,
        frame: &mut canvas::Frame,
        row: usize,
        row_top: f32,
        width: f32,
        hover: Option<(usize, u8)>,
    ) {
        let Some(&raw_index) = self.indices.get(row) else {
            return;
        };
        let index = raw_index as usize;
        let s = self.tokens.ui_scale;
        let height = self.row_height;
        let name = self.snapshot.name(index);
        let folder = self.snapshot.is_folder(index);
        let selected = self.selected_index == Some(raw_index);
        let hovered = hover.is_some();
        if selected {
            frame.fill_rectangle(
                Point::new(0.0, row_top),
                Size::new(width, height),
                self.tokens.ui.bg_hover.to_iced(),
            );
        } else if hovered {
            frame.fill_rectangle(
                Point::new(0.0, row_top),
                Size::new(width, height),
                self.tokens.ui.bg_surface.to_iced(),
            );
        }
        let text_color = if selected {
            self.tokens.ui.accent.to_iced()
        } else if folder {
            self.tokens.ui.text_primary.to_iced()
        } else {
            self.tokens.ui.text_secondary.to_iced()
        };
        if folder {
            draw_text_line(
                frame,
                &format!("▸ {name}"),
                Point::new(6.0 * s, row_top + 9.0 * s),
                width - 12.0 * s,
                style::FONT_HUD * s,
                fonts::GEIST,
                text_color,
            );
            return;
        }
        if let Some(thumb) = self.thumb_rect(row, 0, width) {
            frame.fill_rectangle(
                Point::new(thumb.x, row_top + thumb.y),
                Size::new(thumb.width, thumb.height),
                self.tokens.ui.bg_base.to_iced(),
            );
            frame.stroke_rectangle(
                Point::new(thumb.x, row_top + thumb.y),
                Size::new(thumb.width, thumb.height),
                canvas::Stroke::default()
                    .with_color(self.tokens.ui.border_subtle.to_iced())
                    .with_width(self.tokens.metrics.border_width),
            );
            draw_text_line(
                frame,
                "◇",
                Point::new(
                    thumb.x + thumb.width * 0.5 - 4.0 * s,
                    row_top + thumb.y + 8.0 * s,
                ),
                thumb.width,
                style::FONT_HUD * s,
                fonts::GEIST,
                self.tokens.ui.text_muted.to_iced(),
            );
        }
        let label = if !self.expanded && self.snapshot.frames(index) > 1 {
            format!("{name} ×{}", self.snapshot.frames(index))
        } else {
            name.to_owned()
        };
        draw_text_line(
            frame,
            &label,
            Point::new(66.0 * s, row_top + 9.0 * s),
            width - 70.0 * s,
            style::FONT_HUD * s,
            fonts::GEIST,
            text_color,
        );
    }

    fn activate(&self, row: usize, col: usize, double: bool, _point: Point) -> Option<Message> {
        if col != 0 {
            return None;
        }
        let index = *self.indices.get(row)? as usize;
        let path = self.snapshot.path(index);
        if self.snapshot.is_folder(index) {
            return Some(Message::Browser(Event::Browse(path)));
        }
        if double {
            Some(Message::Browser(Event::Open(path)))
        } else {
            Some(Message::Browser(Event::Select(path)))
        }
    }

    fn right_click(&self, _row: usize, _col: usize, _point: Point) -> Option<Message> {
        None
    }

    fn empty_right_click(&self, _point: Point) -> Option<Message> {
        None
    }

    fn drag(&self, row: usize, col: usize) -> Option<DragPayload> {
        if col != 0 {
            return None;
        }
        let index = *self.indices.get(row)? as usize;
        if self.snapshot.is_folder(index) {
            return None;
        }
        Some(DragPayload::Path(self.snapshot.path(index)))
    }

    fn scroll_background(&self) -> iced::Color {
        self.tokens.ui.bg_panel.to_iced()
    }

    fn scroll_bar_color(&self) -> iced::Color {
        self.tokens.ui.border_strong.to_iced()
    }
}

fn snap_drop_time(app: &App, viewport: &TimelineViewport, width: f32, raw_time: TimeUs) -> TimeUs {
    if width <= 0.0 {
        return raw_time;
    }
    let threshold_us = ((viewport.span_us() as f64) * 8.0 / f64::from(width)).max(1.0) as TimeUs;
    let mut best = raw_time;
    let mut best_distance = threshold_us.saturating_add(1);
    let mut consider = |candidate: TimeUs| {
        let distance = candidate.saturating_sub(raw_time).abs();
        if distance <= threshold_us && distance < best_distance {
            best_distance = distance;
            best = candidate.max(0);
        }
    };
    consider(app.transport.playhead_us());
    for track in &app.snapshot.project().timeline.tracks {
        for clip in &track.clips {
            consider(clip.timeline_start);
            consider(clip.timeline_end());
        }
    }
    best.max(0)
}

/// Masks the pointer during internal drag and paints a theme-driven drop highlight.
pub(crate) struct DropTarget<'a>(pub &'a App, pub bool);

impl canvas::Program<Message> for DropTarget<'_> {
    type State = ();

    fn update(
        &self,
        _: &mut (),
        event: &iced::Event,
        bounds: Rectangle,
        cursor: iced::mouse::Cursor,
    ) -> Option<canvas::Action<Message>> {
        let drag = &self.0.browser.drag;
        if drag.load().is_none() {
            return None;
        }
        if matches!(
            event,
            iced::Event::Mouse(iced::mouse::Event::CursorMoved { .. })
        ) {
            if cursor.position_in(bounds).is_some() {
                return Some(canvas::Action::request_redraw());
            }
            return None;
        }
        if matches!(
            event,
            iced::Event::Mouse(iced::mouse::Event::ButtonReleased(
                iced::mouse::Button::Left
            ))
        ) {
            let pos = cursor.position_in(bounds)?;
            let payload = drag.swap(None)?;
            let destination = if self.1 {
                Destination::Pool
            } else {
                let viewport = self.0.timeline_viewport(bounds.width).without_ruler();
                let geometry = crate::timeline::TrackLayout::new(&viewport, self.0.tokens.ui_scale);
                let track = self
                    .0
                    .snapshot
                    .project()
                    .timeline
                    .tracks
                    .get(geometry.track_index_at_y(pos.y));
                let raw_time = viewport.x_to_time(pos.x).max(0);
                Destination::Timeline(
                    snap_drop_time(self.0, &viewport, bounds.width, raw_time),
                    track.map(|t| t.id.clone()),
                )
            };
            return Some(
                canvas::Action::publish(Message::Browser(Event::Drop(
                    (*payload).clone(),
                    destination,
                )))
                .and_capture(),
            );
        }
        None
    }

    fn draw(
        &self,
        _: &(),
        renderer: &iced::Renderer,
        _: &Theme,
        bounds: Rectangle,
        cursor: iced::mouse::Cursor,
    ) -> Vec<canvas::Geometry> {
        let Some(payload) = self.0.browser.drag.load_full() else {
            return Vec::new();
        };
        let Some(pos) = cursor.position_in(bounds) else {
            return Vec::new();
        };
        let mut frame = canvas::Frame::new(renderer, bounds.size());
        let tokens = &self.0.tokens;
        let color = tokens.nle.selection_ring.to_iced();
        if self.1 {
            frame.fill_rectangle(
                Point::ORIGIN,
                bounds.size(),
                tokens.nle.work_area_fill.to_iced(),
            );
            frame.stroke_rectangle(
                Point::ORIGIN,
                bounds.size(),
                canvas::Stroke::default()
                    .with_color(color)
                    .with_width(tokens.metrics.border_width.max(1.0)),
            );
        } else {
            let viewport = self.0.timeline_viewport(bounds.width).without_ruler();
            let layout = crate::timeline::TrackLayout::new(&viewport, tokens.ui_scale);
            let index = layout.track_index_at_y(pos.y);
            frame.fill_rectangle(
                Point::new(0.0, layout.track_top(index)),
                Size::new(bounds.width, layout.track_height_at(index)),
                tokens.nle.work_area_fill.to_iced(),
            );
            let snapped = snap_drop_time(
                self.0,
                &viewport,
                bounds.width,
                viewport.x_to_time(pos.x).max(0),
            );
            let guide_x = viewport.time_to_x(snapped).clamp(0.0, bounds.width);
            frame.fill_rectangle(
                Point::new(guide_x, 0.0),
                Size::new(tokens.metrics.border_width, bounds.height),
                color,
            );
            let label = match &*payload {
                DragPayload::Path(path) => path
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                DragPayload::Asset(id) => id.to_string(),
            };
            let mut text = canvas::Text::from(label);
            text.position = Point::new(pos.x + 8.0, pos.y);
            text.color = tokens.ui.text_primary.to_iced();
            text.size = (style::FONT_CONTROL * tokens.ui_scale).into();
            text.font = fonts::GEIST_MONO;
            frame.fill_text(text);
        }
        vec![frame.into_geometry()]
    }
}

/// Full-window pointer tracker and drag-release guard layered above the editor.
///
/// When no internal drag is active it only records the last cursor position and never captures
/// events, so ordinary clicks produce no `App::Message` traffic.
pub(crate) struct DragOverlay<'a> {
    pub app: &'a App,
}

impl canvas::Program<Message> for DragOverlay<'_> {
    type State = ();

    fn update(
        &self,
        _: &mut (),
        event: &iced::Event,
        bounds: Rectangle,
        cursor: iced::mouse::Cursor,
    ) -> Option<canvas::Action<Message>> {
        if let iced::Event::Mouse(iced::mouse::Event::CursorMoved { position }) = event
            && let Ok(mut tracker) = self.app.cursor_tracker.lock()
        {
            *tracker = *position;
        }
        if self.app.browser.drag.load().is_none() {
            return None;
        }
        let cancel = matches!(
            event,
            iced::Event::Mouse(iced::mouse::Event::ButtonReleased(
                iced::mouse::Button::Left
            )) | iced::Event::Window(iced::window::Event::Unfocused)
        );
        if cancel {
            return Some(canvas::Action::publish(Message::Browser(Event::DragEnded)));
        }
        if matches!(
            event,
            iced::Event::Keyboard(iced::keyboard::Event::KeyPressed {
                key: iced::keyboard::Key::Named(iced::keyboard::key::Named::Escape),
                ..
            })
        ) {
            return Some(canvas::Action::publish(Message::Browser(Event::DragEnded)).and_capture());
        }
        if matches!(
            event,
            iced::Event::Mouse(iced::mouse::Event::CursorMoved { .. })
        ) && cursor.position_in(bounds).is_some()
        {
            return Some(canvas::Action::request_redraw());
        }
        None
    }

    fn draw(
        &self,
        _: &(),
        renderer: &iced::Renderer,
        _: &Theme,
        bounds: Rectangle,
        cursor: iced::mouse::Cursor,
    ) -> Vec<canvas::Geometry> {
        let Some(payload) = self.app.browser.drag.load_full() else {
            return Vec::new();
        };
        let Some(pos) = cursor.position_in(bounds) else {
            return Vec::new();
        };
        let tokens = &self.app.tokens;
        let label = match &*payload {
            DragPayload::Path(path) => path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default(),
            DragPayload::Asset(id) => id.to_string(),
        };
        let mut frame = canvas::Frame::new(renderer, bounds.size());
        let mut text = canvas::Text::from(label);
        text.position = Point::new(pos.x + 10.0, pos.y + 6.0);
        text.color = tokens.ui.text_primary.to_iced();
        text.size = (style::FONT_CONTROL * tokens.ui_scale).into();
        text.font = fonts::GEIST_MONO;
        frame.fill_text(text);
        vec![frame.into_geometry()]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::tests::{test_app_with_project, test_renderer};
    use iced::advanced::layout;
    use iced::advanced::widget::Tree;
    use kerframe_core::{CanvasSettings, Project};

    struct TestModel {
        rows: usize,
        row_height: f32,
        revision: u64,
    }

    impl CardListModel for TestModel {
        fn scroll_epoch(&self) -> u64 {
            1
        }
        fn content_revision(&self) -> u64 {
            self.revision
        }
        fn row_count(&self) -> usize {
            self.rows
        }
        fn row_top(&self, row: usize) -> f32 {
            row as f32 * self.row_height
        }
        fn row_height(&self, _row: usize) -> f32 {
            self.row_height
        }
        fn total_height(&self) -> f32 {
            self.rows as f32 * self.row_height
        }
        fn row_at(&self, y: f32) -> Option<usize> {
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
        fn activate(
            &self,
            _row: usize,
            _col: usize,
            _double: bool,
            _point: Point,
        ) -> Option<Message> {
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

    #[test]
    fn wheel_scrolling_and_4000_cursor_moves_stay_local() -> Result<(), Box<dyn std::error::Error>>
    {
        let mut renderer = test_renderer()?;
        let app = test_app_with_project(Project::new(CanvasSettings::default()))?;
        let widget = CardListWidget::new(
            TestModel {
                rows: 1000,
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
        let viewport = bounds;
        {
            let style = iced::advanced::renderer::Style::default();
            element.as_widget().draw(
                &tree,
                &mut renderer,
                &Theme::Dark,
                &style,
                Layout::new(&node),
                iced::mouse::Cursor::Unavailable,
                &viewport,
            );
        }
        let mut clipboard = iced::advanced::clipboard::Null;
        let mut messages = Vec::new();
        let mut send = |tree: &mut Tree,
                        event: iced::Event,
                        cursor: iced::mouse::Cursor,
                        messages: &mut Vec<Message>| {
            let mut shell = Shell::new(messages);
            element.as_widget_mut().update(
                tree,
                &event,
                Layout::new(&node),
                cursor,
                &renderer,
                &mut clipboard,
                &mut shell,
                &viewport,
            );
            shell.redraw_request()
        };
        let cursor = iced::mouse::Cursor::Available(Point::new(20.0, 20.0));
        let _ = send(
            &mut tree,
            iced::Event::Mouse(iced::mouse::Event::WheelScrolled {
                delta: iced::mouse::ScrollDelta::Lines { x: 0.0, y: -2.0 },
            }),
            cursor,
            &mut messages,
        );
        assert!(messages.is_empty());
        let scrolled = tree.state.downcast_ref::<ListState>().scroll;
        assert!(scrolled > 0.0, "wheel must move local scroll state");
        for index in 0..4000u32 {
            let x = 10.0 + (index % 8) as f32;
            let y = 10.0 + ((index / 8) % 8) as f32;
            let cursor = iced::mouse::Cursor::Available(Point::new(x, y));
            let _ = send(
                &mut tree,
                iced::Event::Mouse(iced::mouse::Event::CursorMoved {
                    position: Point::new(x, y),
                }),
                cursor,
                &mut messages,
            );
        }
        assert!(
            messages.is_empty(),
            "cursor motion must not publish App messages"
        );
        let after = tree.state.downcast_ref::<ListState>().scroll;
        assert!((after - scrolled).abs() < f32::EPSILON);
        let redraw = send(
            &mut tree,
            iced::Event::Window(iced::window::Event::RedrawRequested(Instant::now())),
            cursor,
            &mut messages,
        );
        assert!(messages.is_empty());
        let _ = redraw;
        let after_redraw = tree.state.downcast_ref::<ListState>().scroll;
        assert!((after_redraw - scrolled).abs() < f32::EPSILON);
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
        let overlay = DragOverlay { app: &app };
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
}
