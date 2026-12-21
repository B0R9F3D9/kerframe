//! Virtualized card list widget shared by Explorer and the Media Pool.
//!
//! One custom widget owns scroll state, hover scrubbing and pointer gestures, paints rows via a
//! single Canvas geometry pass and uploads all visible thumbnails through one
//! `FilmstripPrimitive` backed by the browser's dedicated atlas.

use super::cards::{
    BrowserCardsService, CardRef, CardSource, PREVIEW_FAST_MAX_HEIGHT, PREVIEW_FAST_MAX_WIDTH,
    PreviewKey, PreviewRequest, Priority, TOOLTIP_PREVIEW_MAX_HEIGHT, TOOLTIP_PREVIEW_MAX_WIDTH,
    zone_target,
};
pub(crate) use super::item_draw::{
    EmptyIcon, ViewGlyph, ViewIcon, asset_icon, asset_path, date, draw_text_line, file_size,
    grid_border, thumbnail_box,
};
use super::item_draw::{Inspection, InspectionInfo, clock, icon, inspect_lines};
use super::monitor::{Pace, ScrubPacer};
use crate::app::Message;
use crate::app::ViewMode;
use crate::app::browser::EntryKind;
use crate::app::browser::Event;
use crate::app::browser::cards;
use crate::app::browser::directory::DirSnapshot;
use crate::app::elided;
use crate::app::import_contract::Destination;
use crate::fonts;
use crate::gpu_primitives::BrowserFilmstripPrimitive;
use crate::style;
use crate::theme::ThemeTokens;
use crate::timeline_geometry::{TimelineView, TimelineViewport};
use iced::Fill;
use iced::advanced::graphics::geometry::Renderer as GeometryRenderer;
use iced::advanced::layout::{self, Layout};
use iced::advanced::widget::{Tree, Widget, tree};
use iced::advanced::{Clipboard, Renderer as _, Shell};
use iced::widget::canvas;
use iced::{Element, Length, Point, Rectangle, Size, Theme, Vector};
use iced_wgpu::primitive::Renderer as PrimitiveRenderer;
use kerframe_core::{ArcSwapOption, AssetId, AssetKind, Project, ProjectSnapshot, TimeUs};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const DRAG_THRESHOLD: f32 = 6.0;
const DOUBLE_CLICK_WINDOW: Duration = Duration::from_millis(450);
const WHEEL_LINE_PX: f32 = 60.0;
const TOOLTIP_OPEN_DELAY: Duration = Duration::from_millis(275);
const TOOLTIP_PREFETCH_DELAY: Duration = Duration::from_millis(60);
const TOOLTIP_HIGH_RES_DEBOUNCE: Duration = Duration::from_millis(200);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DragPayload {
    Path(PathBuf),
    Asset(AssetId),
}

pub(crate) type DragSlot = Arc<ArcSwapOption<DragPayload>>;

pub(crate) trait CardListModel {
    fn inspection_theme(&self) -> Option<&ThemeTokens> {
        None
    }
    fn usage(&self, _id: &AssetId) -> Option<u32> {
        None
    }
    fn scroll_epoch(&self) -> u64;
    fn model_revision(&self) -> u64;
    fn row_count(&self) -> usize;
    fn row_top(&self, row: usize, _width: f32) -> f32;
    fn row_height(&self, row: usize, _width: f32) -> f32;
    fn total_height(&self, _width: f32) -> f32;
    fn row_at(&self, y: f32, _width: f32) -> Option<usize>;
    fn cell_count(&self, row: usize) -> usize;
    fn cell_at(&self, row: usize, x: f32, width: f32) -> Option<(usize, Rectangle)>;
    fn cell_visual(&self, row: usize, col: usize) -> bool;
    fn cell_inspectable(&self, row: usize, col: usize) -> bool;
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

#[derive(Clone, Copy)]
struct Tooltip {
    item: (usize, usize),
    due: Instant,
    prefetch_due: Instant,
    point: Point,
}
impl Tooltip {
    fn moved(previous: Option<Self>, item: (usize, usize), point: Point, now: Instant) -> Self {
        let (due, prefetch_due) = previous.filter(|t| t.item == item).map_or(
            (now + TOOLTIP_OPEN_DELAY, now + TOOLTIP_PREFETCH_DELAY),
            |t| (t.due, t.prefetch_due),
        );
        Self {
            due,
            prefetch_due,
            item,
            point,
        }
    }
}
struct RenderCache {
    tooltip_info: Option<Arc<InspectionInfo>>,
    primitive: BrowserFilmstripPrimitive,
    visual_key: Option<VisualKey>,
    tooltip_primitive: BrowserFilmstripPrimitive,
    tooltip_key: Option<(usize, usize, u8, u64)>,
    tooltip_info_key: Option<(usize, usize, u64)>,
}
impl Default for RenderCache {
    fn default() -> Self {
        Self {
            primitive: BrowserFilmstripPrimitive::new(Vec::new(), None),
            visual_key: None,
            tooltip_primitive: BrowserFilmstripPrimitive::new(vec![], None),
            tooltip_key: None,
            tooltip_info_key: None,
            tooltip_info: None,
        }
    }
}
struct ListState {
    render: RefCell<RenderCache>,
    scroll: f32,
    epoch: u64,
    content_revision: u64,
    hover: Option<(usize, usize, u8)>,

    geometry_cache: canvas::Cache,

    tooltip: Option<Tooltip>,
    tooltip_pacer: ScrubPacer,
    tooltip_request: Option<PreviewRequest>,
    tooltip_preview_item: Option<(usize, usize)>,
    tooltip_last_key: Option<PreviewKey>,
    tooltip_moved_at: Option<Instant>,
    displayed_picture: Option<(CardSource, cards::Picture)>,

    grab: Option<f32>,
    quiet_until: Option<Instant>,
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
            render: RefCell::default(),
            scroll: 0.0,
            epoch: u64::MAX,
            content_revision: u64::MAX,
            hover: None,

            geometry_cache: canvas::Cache::new(),

            tooltip: None,
            tooltip_pacer: ScrubPacer::default(),
            tooltip_request: None,
            tooltip_preview_item: None,
            tooltip_last_key: None,
            tooltip_moved_at: None,
            displayed_picture: None,

            grab: None,
            quiet_until: None,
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

impl ListState {
    fn cancel_tooltip_request(&mut self) {
        self.tooltip_pacer.reset();
        self.tooltip_request = None;
        self.tooltip_preview_item = None;
        self.tooltip_last_key = None;
        self.tooltip_moved_at = None;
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
    revision: u64,
    service: Arc<BrowserCardsService>,
    project: Arc<ProjectSnapshot>,
    project_dir: Option<PathBuf>,
    drag_slot: DragSlot,
    width: Length,
    height: Length,
    _message: std::marker::PhantomData<&'a Message>,
}

impl<'a, M: CardListModel> CardListWidget<'a, M> {
    pub(crate) fn new(
        model: M,
        service: Arc<BrowserCardsService>,
        project: Arc<ProjectSnapshot>,
        project_dir: Option<PathBuf>,
        drag_slot: DragSlot,
    ) -> Self {
        Self {
            revision: model.model_revision(),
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

fn max_scroll<M: CardListModel>(model: &M, width: f32, height: f32) -> f32 {
    (model.total_height(width) - height).max(0.0)
}

fn scroll_offset<M: CardListModel>(model: &M, state: &mut ListState, width: f32, height: f32) {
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
    let max = max_scroll(model, width, height);
    if !state.scroll.is_finite() {
        state.scroll = 0.0;
    }
    state.scroll = state.scroll.clamp(0.0, max);
}

fn visible_range<M: CardListModel>(
    model: &M,
    scroll: f32,
    width: f32,
    height: f32,
) -> Option<(usize, usize)> {
    if model.row_count() == 0 || height <= 0.0 {
        return None;
    }
    let start = model
        .row_at(scroll.max(0.0), width)
        .unwrap_or(0)
        .min(model.row_count().saturating_sub(1));
    let mut end = start;
    let bottom = scroll + height;
    while end < model.row_count() {
        let top = model.row_top(end, width);
        if top > bottom {
            break;
        }
        end += 1;
        if model.row_height(end.saturating_sub(1), width) <= 0.0 {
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
    let row = model.row_at(content_y, bounds.width)?;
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
    fn visual_hover(&self, state: &ListState, bounds: Rectangle) -> Option<(usize, usize, u8)> {
        if state.content_revision != self.revision || state.dragging || state.grab.is_some() {
            return None;
        }
        match state.pending_cursor {
            Some(Some(p))
                if bounds.contains(p)
                    && state.quiet_until.is_none_or(|due| Instant::now() >= due) =>
            {
                hover_at(&self.model, state, bounds, p)
            }
            Some(_) => None,
            None => state.hover,
        }
    }
    fn sync_render(&self, state: &ListState, bounds: Rectangle) {
        let key = VisualKey {
            revision: self.revision,
            cards_version: self.service.version(),
            hover: self.visual_hover(state, bounds),
            scroll_bits: state.scroll.to_bits(),
            width_bits: bounds.width.to_bits(),
            height_bits: bounds.height.to_bits(),
        };
        let mut cache = state.render.borrow_mut();
        if cache.visual_key == Some(key) {
            return;
        }
        if cache
            .visual_key
            .is_none_or(|old| old.revision != key.revision)
        {
            cache.tooltip_key = None;
            cache.tooltip_info_key = None;
        }
        cache.visual_key = Some(key);
        state.geometry_cache.clear();

        if bounds.width < 1.0 || bounds.height < 1.0 {
            cache
                .primitive
                .replace_contents(BrowserFilmstripPrimitive::new(Vec::new(), None));
            return;
        }
        let mut placements = Vec::new();
        if let Some((start, end)) =
            visible_range(&self.model, state.scroll, bounds.width, bounds.height)
        {
            for row in start..end {
                for col in 0..self.model.cell_count(row) {
                    let Some(thumb) = self.model.thumb_rect(row, col, bounds.width) else {
                        continue;
                    };
                    let Some(card) = self.model.cell_ref(row, col) else {
                        continue;
                    };
                    let zone = key
                        .hover
                        .filter(|(hover_row, hover_col, zone)| {
                            *hover_row == row && *hover_col == col && *zone > 0
                        })
                        .map_or(0, |(_, _, zone)| zone);
                    let local = Rectangle {
                        x: thumb.x,
                        y: thumb.y + self.model.row_top(row, bounds.width) - state.scroll,
                        width: thumb.width,
                        height: thumb.height,
                    };
                    placements.push((card, zone, ndc_rect(local, 0.0, bounds)));
                }
            }
        }
        cache
            .primitive
            .replace_contents(self.service.build_primitive_for_visible(&placements));
    }

    fn queue_visible(&self, state: &mut ListState, bounds: Rectangle) {
        let Some((start, end)) =
            visible_range(&self.model, state.scroll, bounds.width, bounds.height)
        else {
            return;
        };
        self.service.begin_visible();
        for row in start..end {
            for col in 0..self.model.cell_count(row) {
                if let Some(CardRef::File { path, .. }) = self.model.cell_ref(row, col) {
                    let kind = EntryKind::from_name(
                        path.file_name().unwrap_or_default().as_encoded_bytes(),
                    );
                    self.service
                        .inspect(path, kind.is_visual() || kind == EntryKind::Audio);
                }
                if let Some(CardRef::Media { asset_id, .. }) = self.model.cell_ref(row, col)
                    && let Some(a) = self.project.project().find_asset(&asset_id)
                {
                    self.service
                        .inspect(asset_path(a, self.project_dir.as_deref()), false);
                }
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

    fn full_preview_key(&self, row: usize, col: usize, zone: u8) -> Option<PreviewKey> {
        let card = self.model.cell_ref(row, col)?;
        if !card.visual() || !self.model.cell_inspectable(row, col) {
            return None;
        }
        let (path, time) = match card {
            CardRef::Media {
                asset_id,
                duration_us,
                ..
            } => {
                let asset = self.project.project().find_asset(&asset_id)?;
                let path = asset_path(asset, self.project_dir.as_deref());
                let still = asset.kind == AssetKind::Image;
                let duration = asset.metadata.duration_us.max(duration_us);
                let time = if still || zone == 0 {
                    0
                } else {
                    zone_target(duration, zone)
                };
                (path, time)
            }
            CardRef::File { path, .. } => {
                let kind =
                    EntryKind::from_name(path.file_name().unwrap_or_default().as_encoded_bytes());
                let duration = self
                    .service
                    .details(&path)
                    .and_then(|details| details.metadata)
                    .map_or(0, |metadata| metadata.duration_us);
                let time = if kind == EntryKind::Images {
                    0
                } else if zone > 0 {
                    zone_target(duration, zone)
                } else {
                    0
                };
                (path, time)
            }
        };
        Some(PreviewKey {
            path,
            source: 0,
            time,
            fast: false,
            max_width: TOOLTIP_PREVIEW_MAX_WIDTH,
            max_height: TOOLTIP_PREVIEW_MAX_HEIGHT,
        })
    }

    fn preview_keys(key: PreviewKey) -> (PreviewKey, PreviewKey, CardSource) {
        let fast = PreviewKey {
            time: key.time / 100_000 * 100_000,
            fast: true,
            max_width: PREVIEW_FAST_MAX_WIDTH,
            max_height: PREVIEW_FAST_MAX_HEIGHT,
            ..key.clone()
        };
        let source = CardSource::File(key.path.clone());
        (key, fast, source)
    }

    fn sync_tooltip_preview(
        &self,
        state: &mut ListState,
        row: usize,
        col: usize,
        zone: u8,
        now: Instant,
    ) -> Option<Instant> {
        let Some(key) = self.full_preview_key(row, col, zone) else {
            state.cancel_tooltip_request();
            state.displayed_picture = None;
            return None;
        };
        let (exact, fast, source) = Self::preview_keys(key);
        let item = (row, col);
        let new_item = state.tooltip_preview_item != Some(item);
        if new_item {
            state.tooltip_preview_item = Some(item);
            state.tooltip_pacer.reset();
            state.tooltip_request = None;
            state.tooltip_last_key = None;
            state.tooltip_moved_at = None;
        }
        if state
            .displayed_picture
            .as_ref()
            .is_some_and(|(displayed_source, _)| displayed_source != &source)
        {
            state.displayed_picture = None;
            state.tooltip_pacer.reset();
            state.tooltip_request = None;
            state.tooltip_last_key = None;
            state.tooltip_moved_at = None;
        }
        if let Some(flight_key) = state.tooltip_pacer.in_flight_key().cloned()
            && let Some(picture) = self.service.full_preview_for(&flight_key)
        {
            if flight_key.path == exact.path && flight_key.source == exact.source {
                state.displayed_picture =
                    Some((CardSource::File(flight_key.path.clone()), picture));
            }
            state.tooltip_pacer.mark_done();
        }
        if let Some(picture) = self.service.full_preview_for(&exact) {
            state.displayed_picture = Some((source, picture));
            state.tooltip_pacer.reset();
            state.tooltip_request = None;
            state.tooltip_last_key = Some(exact);
            state.tooltip_moved_at = None;
            return None;
        }
        let first_key = state.tooltip_last_key.is_none();
        let key_changed = !first_key && state.tooltip_last_key.as_ref() != Some(&exact);
        let settled = if first_key {
            state.tooltip_last_key = Some(exact.clone());
            state.tooltip_moved_at = None;
            true
        } else if key_changed {
            state.tooltip_last_key = Some(exact.clone());
            state.tooltip_moved_at = Some(now);
            false
        } else {
            state.tooltip_moved_at.is_none_or(|moved| {
                now.saturating_duration_since(moved) >= TOOLTIP_HIGH_RES_DEBOUNCE
            })
        };
        if state
            .tooltip_pacer
            .should_cancel(&exact, &fast, settled, now)
        {
            state.tooltip_request = None;
        }
        let fast_cached = self.service.full_preview_for(&fast);
        let debounce_due = state
            .tooltip_moved_at
            .map(|moved| moved + TOOLTIP_HIGH_RES_DEBOUNCE);
        match state.tooltip_pacer.step(
            exact.clone(),
            fast.clone(),
            settled,
            false,
            fast_cached.is_some(),
            now,
        ) {
            Pace::CachedExact => {
                if let Some(picture) = self.service.full_preview_for(&exact) {
                    state.displayed_picture = Some((source, picture));
                }
                state.tooltip_request = None;
                None
            }
            Pace::CachedFast => {
                if let Some(picture) = fast_cached {
                    state.displayed_picture = Some((source, picture));
                }
                state.tooltip_request = None;
                debounce_due
            }
            Pace::Send(key, fast) => {
                state.tooltip_request = Some(self.service.request_full_preview(key));
                if fast || !settled { debounce_due } else { None }
            }
            Pace::Pending => (!settled).then_some(debounce_due).flatten(),
            Pace::Wait(at) => Some(debounce_due.map_or(at, |due| at.min(due))),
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
        let node = layout::atomic(limits, self.width, self.height);
        let b = node.bounds();
        let state = _tree.state.downcast_mut::<ListState>();
        if state.render.get_mut().visual_key.is_none_or(|key| {
            key.width_bits != b.width.to_bits() || key.height_bits != b.height.to_bits()
        }) {
            state.visible_dirty = true;
        }
        scroll_offset(&self.model, state, b.width, b.height);
        node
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
        scroll_offset(&self.model, state, bounds.width, bounds.height);
        let content_revision = self.revision;
        if state.render.borrow().visual_key.is_none_or(|k| {
            k.width_bits != bounds.width.to_bits() || k.height_bits != bounds.height.to_bits()
        }) {
            state.visible_dirty = true;
        }
        if state.content_revision != content_revision {
            state.tooltip = None;
            state.cancel_tooltip_request();
            state.render.get_mut().tooltip_key = None;
            state.render.get_mut().tooltip_info_key = None;
            state.content_revision = content_revision;
            state.visible_dirty = true;
            state.visible_due = None;
            if state.hover.take().is_some() {
                self.service.clear_hover();
            }
        }
        let max = max_scroll(&self.model, bounds.width, bounds.height);
        let thumb = (bounds.height * bounds.height / self.model.total_height(bounds.width).max(1.))
            .max(18.)
            .min(bounds.height);
        let travel = bounds.height - thumb;
        match event {
            iced::Event::Mouse(iced::mouse::Event::CursorMoved { position })
                if inside && state.grab.is_none() && state.press.is_none() && !state.dragging =>
            {
                let now = Instant::now();
                let previous = state.tooltip;
                let next = hover_at(&self.model, state, bounds, *position)
                    .filter(|(r, c, _)| self.model.cell_inspectable(*r, *c))
                    .map(|(r, c, _)| Tooltip::moved(previous, (r, c), *position, now));
                if previous.map(|tip| tip.item) != next.map(|tip| tip.item) {
                    state.cancel_tooltip_request();
                }
                state.tooltip = next;
                if previous.is_some() && next.is_none() {
                    shell.request_redraw();
                }
                if let Some(tooltip) = next {
                    if tooltip.prefetch_due > now {
                        shell.request_redraw_at(tooltip.prefetch_due);
                    }
                    if tooltip.due > now {
                        shell.request_redraw_at(tooltip.due);
                    }
                }
            }
            iced::Event::Mouse(_) | iced::Event::Window(iced::window::Event::Unfocused)
                if state.tooltip.take().is_some() || state.tooltip_request.is_some() =>
            {
                state.tooltip = None;
                state.cancel_tooltip_request();
                shell.request_redraw();
            }
            _ => (),
        }
        let mut scrollbar = false;
        match event {
            iced::Event::Mouse(iced::mouse::Event::ButtonPressed(iced::mouse::Button::Left))
                if inside && max > 0. && travel > 0. && !state.dragging =>
            {
                if let Some(p) = pos
                    && p.x >= bounds.x + bounds.width - 12.
                {
                    let offset = p.y - bounds.y - state.scroll / max * travel;
                    state.grab = Some(if (0. ..=thumb).contains(&offset) {
                        offset
                    } else {
                        thumb / 2.
                    });
                    scrollbar = true;
                }
            }
            iced::Event::Mouse(iced::mouse::Event::CursorMoved { .. }) if state.grab.is_some() => {
                scrollbar = true
            }
            iced::Event::Mouse(iced::mouse::Event::ButtonReleased(iced::mouse::Button::Left))
                if state.grab.is_some() =>
            {
                state.grab = None;
                shell.capture_event();
                return;
            }
            _ => (),
        }
        if scrollbar
            || (inside
                && matches!(
                    event,
                    iced::Event::Mouse(iced::mouse::Event::WheelScrolled { .. })
                ))
        {
            state.pending_cursor = None;
            state.quiet_until = Some(Instant::now() + Duration::from_millis(100));
            state.tooltip = None;
            state.cancel_tooltip_request();
            if state.hover.take().is_some() {
                self.service.clear_hover();
            }
            shell.request_redraw();
            if scrollbar {
                if let (Some(p), Some(offset)) = (pos, state.grab) {
                    state.scroll = ((p.y - bounds.y - offset) / travel.max(1.)).clamp(0., 1.) * max;
                }
                state.visible_dirty = true;
                state.visible_due = Some(Instant::now() + BrowserCardsService::visible_debounce());
                shell.capture_event();
                return;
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
                    state.visible_dirty = false;
                    self.queue_visible(state, bounds);
                }
                if let Some(due) = state.quiet_until
                    && due > *now
                    && state.pending_cursor.is_some()
                    && state.press.is_none()
                {
                    shell.request_redraw_at(due);
                } else if let Some(pending) = state.pending_cursor.take() {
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
                if let Some(t) = state.tooltip
                    && *now < t.due
                {
                    shell.request_redraw_at(t.due);
                }
                if let Some(tooltip) = state.tooltip {
                    if *now < tooltip.prefetch_due {
                        shell.request_redraw_at(tooltip.prefetch_due);
                    } else {
                        let target = state
                            .hover
                            .filter(|(row, col, _)| (*row, *col) == tooltip.item)
                            .or_else(|| {
                                hover_at(&self.model, state, bounds, tooltip.point)
                                    .filter(|(row, col, _)| (*row, *col) == tooltip.item)
                            });
                        if let Some((row, col, zone)) = target
                            && let Some(next) =
                                self.sync_tooltip_preview(state, row, col, zone, *now)
                            && next > *now
                        {
                            shell.request_redraw_at(next);
                        }
                    }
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
                let max = max_scroll(&self.model, bounds.width, bounds.height);
                state.scroll = (state.scroll - dy).clamp(0.0, max);
                if state.scroll != old {
                    state.visible_dirty = true;
                    state.visible_due =
                        Some(Instant::now() + BrowserCardsService::visible_debounce());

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
                if let Some(row) = self.model.row_at(content_y, bounds.width)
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
                        .row_at(content_y, bounds.width)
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
                let Some(row) = self.model.row_at(content_y, bounds.width) else {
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
                if state.tooltip.take().is_some() || state.tooltip_request.is_some() {
                    state.cancel_tooltip_request();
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

    fn overlay<'b>(
        &'b mut self,
        tree: &'b mut Tree,
        layout: Layout<'b>,
        _: &iced::Renderer,
        _: &Rectangle,
        translation: Vector,
    ) -> Option<iced::advanced::overlay::Element<'b, Message, Theme, iced::Renderer>> {
        let state = tree.state.downcast_ref::<ListState>();
        let Tooltip {
            due, point, item, ..
        } = state.tooltip?;
        let now = Instant::now();
        if now < due || self.drag_slot.load().is_some() || state.press.is_some() {
            return None;
        }
        let (row, col, zone) = self.visual_hover(state, layout.bounds())?;
        if item != (row, col)
            || state.content_revision != self.revision
            || !self.model.cell_inspectable(row, col)
        {
            return None;
        }
        let card = self.model.cell_ref(row, col)?;
        let source = match &card {
            CardRef::File { path, .. } => CardSource::File(path.clone()),
            CardRef::Media { asset_id, .. } => {
                let asset = self.project.project().find_asset(asset_id)?;
                CardSource::File(asset_path(asset, self.project_dir.as_deref()))
            }
        };
        let picture = self
            .full_preview_key(row, col, zone)
            .and_then(|key| {
                let (exact, fast, _) = Self::preview_keys(key);
                self.service
                    .full_preview_for(&exact)
                    .or_else(|| self.service.full_preview_for(&fast))
            })
            .or_else(|| {
                state
                    .displayed_picture
                    .as_ref()
                    .filter(|(displayed_source, _)| displayed_source == &source)
                    .map(|(_, picture)| picture.clone())
            });
        self.sync_render(state, layout.bounds());
        let bounds = layout.bounds();
        let tokens = self.model.inspection_theme()?;
        let cache_key = (row, col, zone, self.service.version());
        let info_key = (row, col, self.service.version());
        let mut cache = state.render.borrow_mut();
        let info_changed = cache.tooltip_info_key != Some(info_key);
        if info_changed {
            cache.tooltip_info_key = Some(info_key);
            let (path, metadata, usage) = match &card {
                CardRef::Media { asset_id, .. } => {
                    let a = self.project.project().find_asset(asset_id)?;
                    (
                        asset_path(a, self.project_dir.as_deref()),
                        Some(&a.metadata),
                        self.model.usage(asset_id),
                    )
                }
                CardRef::File { path, .. } => (path.clone(), None, None),
            };
            let details = self.service.details(&path).unwrap_or_default();
            let lines = inspect_lines(
                &path,
                metadata.or(details.metadata.as_deref()),
                details.stats,
                usage,
            );
            let kind =
                EntryKind::from_name(path.file_name().unwrap_or_default().as_encoded_bytes());
            cache.tooltip_info = Some(Arc::new(InspectionInfo::new(kind, lines)));
        }
        if picture.is_none() && cache.tooltip_key != Some(cache_key) {
            cache.tooltip_primitive.replace_contents(
                self.service
                    .build_primitive_for_visible(&[(card, zone, [-1., 1., 1., -1.])]),
            );
            cache.tooltip_key = Some(cache_key);
        }
        let primitive = cache.tooltip_primitive.clone();
        let info = Arc::clone(cache.tooltip_info.as_ref()?);
        Some(iced::advanced::overlay::Element::new(Box::new(
            Inspection::new(
                tokens,
                info,
                zone,
                primitive,
                picture,
                Point::new(bounds.x + bounds.width + 8., point.y) + translation,
            ),
        )))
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
        self.sync_render(state, bounds);
        let visual_hover = self.visual_hover(state, bounds);
        let geometry = state.geometry_cache.draw(renderer, bounds.size(), |frame| {
            frame.fill_rectangle(
                Point::ORIGIN,
                Size::new(bounds.width, bounds.height),
                self.model.scroll_background(),
            );
            if let Some((start, end)) =
                visible_range(&self.model, state.scroll, bounds.width, bounds.height)
            {
                for row in start..end {
                    let row_top = self.model.row_top(row, bounds.width) - state.scroll;
                    let hover = visual_hover
                        .filter(|(hover_row, _, _)| *hover_row == row)
                        .map(|(_, col, zone)| (col, zone));
                    self.model
                        .draw_row(frame, row, row_top, bounds.width, hover);
                }
            }
            let total = self.model.total_height(bounds.width);
            if total > bounds.height && bounds.height > 0.0 {
                let track_height = bounds.height;
                let thumb_height = (bounds.height * (bounds.height / total))
                    .max(18.0)
                    .min(track_height);
                let max = total - bounds.height;
                let thumb_y = if max > 0.0 {
                    (state.scroll / max) * (track_height - thumb_height)
                } else {
                    0.0
                };
                frame.fill_rectangle(
                    Point::new(bounds.width - 7.0, thumb_y),
                    Size::new(5.0, thumb_height),
                    self.model.scroll_bar_color(),
                );
            }
        });
        let clipped = bounds.intersection(viewport).unwrap_or(bounds);
        renderer.with_layer(clipped, |renderer| {
            renderer.with_translation(Vector::new(bounds.x, bounds.y), |renderer| {
                GeometryRenderer::draw_geometry(renderer, geometry);
            });
            PrimitiveRenderer::draw_primitive(
                renderer,
                bounds,
                state.render.borrow().primitive.clone(),
            );
        });
    }
}

pub(crate) struct ExplorerListModel<'a> {
    pub cards: Arc<BrowserCardsService>,
    pub snapshot: Arc<DirSnapshot>,
    pub indices: Arc<[u32]>,
    pub selected_index: Option<u32>,
    pub expanded: bool,
    pub epoch: u64,
    pub content_revision: u64,
    pub tokens: &'a ThemeTokens,
    pub view: ViewMode,
    pub columns: usize,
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
    fn inspection_theme(&self) -> Option<&ThemeTokens> {
        Some(self.tokens)
    }
    fn scroll_epoch(&self) -> u64 {
        self.epoch
    }

    fn model_revision(&self) -> u64 {
        let selected = u64::from(self.selected_index.unwrap_or(u32::MAX));
        (self.content_revision
            ^ (self.columns as u64).rotate_left(45)
            ^ u64::from(self.view as u8).rotate_left(53))
        .rotate_left(13)
        .wrapping_mul(0x9E37_79B9_7F4A_7C15)
            ^ selected.rotate_left(29)
            ^ u64::from(self.expanded).rotate_left(41)
            ^ self.theme_fingerprint()
            ^ (self.row_height.to_bits() as u64)
    }

    fn row_count(&self) -> usize {
        self.indices.len().div_ceil(self.columns)
    }

    fn row_top(&self, row: usize, width: f32) -> f32 {
        row as f32 * self.row_height(0, width)
    }

    fn row_height(&self, _row: usize, width: f32) -> f32 {
        if self.columns > 1 {
            (width / self.columns as f32 - 8. * self.tokens.ui_scale).max(1.) * 9. / 16.
                + 28. * self.tokens.ui_scale
        } else {
            self.row_height
        }
    }

    fn total_height(&self, width: f32) -> f32 {
        self.row_count() as f32 * self.row_height(0, width)
    }

    fn row_at(&self, y: f32, width: f32) -> Option<usize> {
        if y < 0.0 || self.indices.is_empty() {
            return None;
        }
        let row = (y / self.row_height(0, width).max(1.0)).floor() as usize;
        (row < self.row_count()).then_some(row)
    }

    fn cell_count(&self, row: usize) -> usize {
        self.indices
            .len()
            .saturating_sub(row * self.columns)
            .min(self.columns)
    }
    fn cell_at(&self, row: usize, x: f32, width: f32) -> Option<(usize, Rectangle)> {
        let w = width / self.columns as f32;
        let col = (x / w) as usize;
        (col < self.cell_count(row)).then_some((
            col,
            Rectangle {
                x: col as f32 * w,
                y: 0.,
                width: w,
                height: self.row_height(0, width),
            },
        ))
    }
    fn cell_visual(&self, row: usize, col: usize) -> bool {
        let Some(&index) = self.indices.get(row * self.columns + col) else {
            return false;
        };
        !self.snapshot.is_folder(index as usize) && self.snapshot.kind(index as usize).is_visual()
    }

    fn cell_inspectable(&self, row: usize, col: usize) -> bool {
        let Some(&index) = self.indices.get(row * self.columns + col) else {
            return false;
        };
        !self.snapshot.is_folder(index as usize)
    }

    fn cell_ref(&self, row: usize, col: usize) -> Option<CardRef> {
        let index = *self.indices.get(row * self.columns + col)? as usize;
        if self.snapshot.is_folder(index) {
            return None;
        }
        let kind = self.snapshot.kind(index);
        Some(CardRef::File {
            path: self.snapshot.path(index),
            visual: kind.is_visual(),
        })
    }

    fn thumb_rect(&self, row: usize, col: usize, width: f32) -> Option<Rectangle> {
        if !self.cell_visual(row, col) {
            return None;
        }
        let s = self.tokens.ui_scale;
        let w = width / self.columns as f32;
        let tw = if self.columns > 1 {
            (w - 8. * s).max(1.)
        } else {
            (if self.view == ViewMode::Table {
                28.
            } else {
                40.
            }) * s
        };
        Some(Rectangle {
            x: w * col as f32 + 4. * s,
            y: if self.columns > 1 {
                4. * s
            } else {
                (self.row_height(0, width) - tw * 9. / 16.) / 2.
            },
            width: tw,
            height: tw * 9. / 16.,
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
        let s = self.tokens.ui_scale;
        let ui = &self.tokens.ui;
        let w = width / self.columns as f32;
        for col in 0..self.cell_count(row) {
            let raw = self.indices[row * self.columns + col];
            let i = raw as usize;
            let x = w * col as f32;
            let grid = self.columns > 1;
            let selected = self.selected_index == Some(raw);
            if selected || hover.is_some_and(|(c, _)| c == col) {
                frame.fill_rectangle(
                    Point::new(x, row_top),
                    Size::new(w, self.row_height(0, width)),
                    if selected { ui.bg_hover } else { ui.bg_surface }.to_iced(),
                );
            }
            if selected && grid {
                grid_border(
                    frame,
                    Rectangle {
                        x,
                        y: row_top,
                        width: w,
                        height: self.row_height(row, width),
                    },
                    self.tokens,
                );
            } else if selected {
                frame.fill_rectangle(
                    Point::new(x, row_top),
                    Size::new(2. * s, self.row_height(row, width)),
                    ui.accent.to_iced(),
                );
            }
            if let Some(rect) = self.thumb_rect(row, col, width) {
                thumbnail_box(frame, rect, row_top, self.tokens);
            }
            let kind = self.snapshot.kind(i);
            let zone = hover.filter(|(c, _)| *c == col).map_or(0, |(_, zone)| zone);
            if !kind.is_visual()
                || !self
                    .cell_ref(row, col)
                    .is_some_and(|card| self.cards.has_tile(&card, zone))
            {
                icon(
                    frame,
                    kind,
                    Point::new(
                        x + if grid {
                            w / 2. - 8. * s
                        } else if self.view == ViewMode::Table {
                            10. * s
                        } else {
                            16. * s
                        },
                        row_top
                            + if grid {
                                self.row_height(0, width) / 2. - 18. * s
                            } else {
                                8. * s
                            },
                    ),
                    s,
                    self.tokens,
                );
            }
            let details = if !grid && (kind != EntryKind::Folder || (self.view == ViewMode::Table))
            {
                self.cards
                    .details(&self.snapshot.path(i))
                    .unwrap_or_default()
            } else {
                Default::default()
            };
            let name = self.snapshot.name(i);
            let label = if !self.expanded && self.snapshot.frames(i) > 1 {
                format!("{name} ×{}", self.snapshot.frames(i))
            } else {
                name.to_owned()
            };
            let inset = if grid {
                4.
            } else if self.view == ViewMode::Table {
                35.
            } else {
                48.
            } * s;
            let y = row_top
                + if grid {
                    self.row_height(0, width) - 20. * s
                } else {
                    8. * s
                };
            let mut reserved = 0.;
            if !grid && !(self.view == ViewMode::Table) {
                let info = match details.metadata.as_deref() {
                    Some(m) if kind == EntryKind::Images => format!(
                        "{}×{} · {}",
                        m.width,
                        m.height,
                        name.rsplit('.').next().unwrap_or_default().to_uppercase()
                    ),
                    Some(m) if kind == EntryKind::Audio => format!(
                        "{} · {}k",
                        clock(m.duration_us),
                        m.audio_streams.first().map_or(0, |v| v.sample_rate / 1000)
                    ),
                    Some(m) => format!(
                        "{} · {}p{:.0}",
                        clock(m.duration_us),
                        m.height,
                        m.fps.map_or(0., |v| v.as_f64())
                    ),
                    None => details
                        .stats
                        .map(|(size, _)| file_size(size))
                        .unwrap_or_default(),
                };
                if !info.is_empty() {
                    let vfr = details.metadata.is_some_and(|m| m.is_vfr);
                    reserved = (elided::measure_text(&info, 11. * s, fonts::GEIST_MONO)
                        + if vfr { 36. * s } else { 9. * s })
                    .min(w * 0.57);
                    if vfr {
                        draw_text_line(
                            frame,
                            "VFR",
                            Point::new(w - 32. * s, y),
                            26. * s,
                            11. * s,
                            fonts::GEIST_MONO,
                            ui.warning.to_iced(),
                        );
                    }
                    draw_text_line(
                        frame,
                        &info,
                        Point::new(w - reserved, y),
                        reserved - if vfr { 34. * s } else { 7. * s },
                        11. * s,
                        fonts::GEIST_MONO,
                        ui.text_muted.to_iced(),
                    );
                }
            }
            draw_text_line(
                frame,
                &label,
                Point::new(x + inset, y),
                w * if self.view == ViewMode::Table {
                    0.35
                } else {
                    1.
                } - inset
                    - 3. * s
                    - reserved,
                style::FONT_HUD * s,
                fonts::GEIST,
                if selected { ui.accent } else { ui.text_primary }.to_iced(),
            );
            if self.view == ViewMode::Table {
                let (bytes, mtime) = details.stats.unwrap_or_else(|| self.snapshot.stats(i));
                for (offset, span, label) in [
                    (
                        0.35,
                        0.19,
                        if kind == EntryKind::Folder {
                            String::new()
                        } else if details.stats.is_none() && mtime == 0 {
                            "—".to_owned()
                        } else {
                            file_size(bytes)
                        },
                    ),
                    (0.54, 0.17, kind.label().into()),
                    (0.71, 0.29, date(mtime)),
                ] {
                    draw_text_line(
                        frame,
                        &label,
                        Point::new(offset * w, y),
                        span * w,
                        10. * s,
                        fonts::GEIST,
                        ui.text_secondary.to_iced(),
                    );
                }
            }
        }
    }
    fn activate(&self, row: usize, col: usize, double: bool, _point: Point) -> Option<Message> {
        let index = *self.indices.get(row * self.columns + col)? as usize;
        let path = self.snapshot.path(index);
        if self.snapshot.is_folder(index) {
            return Some(Message::Browser(Event::Browse(path)));
        }
        if double
            || matches!(
                self.snapshot.kind(index),
                EntryKind::Video | EntryKind::Audio | EntryKind::Images
            )
        {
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
        let index = *self.indices.get(row * self.columns + col)? as usize;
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

fn snap_drop_time(
    project: &Project,
    playhead_us: TimeUs,
    viewport: &TimelineViewport,
    width: f32,
    raw_time: TimeUs,
) -> TimeUs {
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
    consider(playhead_us);
    for track in &project.timeline.tracks {
        for clip in &track.clips {
            consider(clip.timeline_start);
            consider(clip.timeline_end());
        }
    }
    best.max(0)
}

/// Data required to resolve a timeline drop without borrowing the application shell.
pub(crate) struct TimelineDropTarget<'a> {
    pub view: TimelineView,
    pub project: &'a Project,
    pub track_heights: &'a BTreeMap<kerframe_core::TrackId, f32>,
    pub snap_enabled: bool,
    pub playhead_us: TimeUs,
}

impl TimelineDropTarget<'_> {
    fn viewport(&self, width: f32) -> TimelineViewport {
        crate::timeline_geometry::apply_track_heights(
            &self.view.viewport(width),
            self.project,
            self.track_heights,
            self.snap_enabled,
        )
        .without_ruler()
    }
}

enum DropTargetKind<'a> {
    Pool,
    Timeline(TimelineDropTarget<'a>),
}

/// Masks the pointer during internal drag and paints a theme-driven drop highlight.
pub(crate) struct DropTarget<'a> {
    drag: DragSlot,
    tokens: &'a ThemeTokens,
    target: DropTargetKind<'a>,
}

impl<'a> DropTarget<'a> {
    pub(crate) fn pool(drag: DragSlot, tokens: &'a ThemeTokens) -> Self {
        Self {
            drag,
            tokens,
            target: DropTargetKind::Pool,
        }
    }

    pub(crate) fn timeline(
        drag: DragSlot,
        tokens: &'a ThemeTokens,
        target: TimelineDropTarget<'a>,
    ) -> Self {
        Self {
            drag,
            tokens,
            target: DropTargetKind::Timeline(target),
        }
    }
}

impl canvas::Program<Message> for DropTarget<'_> {
    type State = ();

    fn update(
        &self,
        _: &mut (),
        event: &iced::Event,
        bounds: Rectangle,
        cursor: iced::mouse::Cursor,
    ) -> Option<canvas::Action<Message>> {
        if self.drag.load().is_none() {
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
            let payload = self.drag.swap(None)?;
            let destination = match &self.target {
                DropTargetKind::Pool => Destination::Pool,
                DropTargetKind::Timeline(target) => {
                    let viewport = target.viewport(bounds.width);
                    let geometry =
                        crate::timeline::TrackLayout::new(&viewport, self.tokens.ui_scale);
                    let track = target
                        .project
                        .timeline
                        .tracks
                        .get(geometry.track_index_at_y(pos.y));
                    let raw_time = viewport.x_to_time(pos.x).max(0);
                    Destination::Timeline(
                        snap_drop_time(
                            target.project,
                            target.playhead_us,
                            &viewport,
                            bounds.width,
                            raw_time,
                        ),
                        track.map(|track| track.id.clone()),
                    )
                }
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
        let Some(payload) = self.drag.load_full() else {
            return Vec::new();
        };
        let Some(pos) = cursor.position_in(bounds) else {
            return Vec::new();
        };
        let mut frame = canvas::Frame::new(renderer, bounds.size());
        let tokens = self.tokens;
        let color = tokens.nle.selection_ring.to_iced();
        match &self.target {
            DropTargetKind::Pool => {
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
            }
            DropTargetKind::Timeline(target) => {
                let viewport = target.viewport(bounds.width);
                let layout = crate::timeline::TrackLayout::new(&viewport, tokens.ui_scale);
                let index = layout.track_index_at_y(pos.y);
                frame.fill_rectangle(
                    Point::new(0.0, layout.track_top(index)),
                    Size::new(bounds.width, layout.track_height_at(index)),
                    tokens.nle.work_area_fill.to_iced(),
                );
                let snapped = snap_drop_time(
                    target.project,
                    target.playhead_us,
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
        }
        vec![frame.into_geometry()]
    }
}

/// Full-window pointer tracker and drag-release guard layered above the editor.
///
/// When no internal drag is active it only records the last cursor position and never captures
/// events, so ordinary clicks produce no `App::Message` traffic.
pub(crate) struct DragOverlay<'a> {
    pub cursor_tracker: Arc<Mutex<Point>>,
    pub drag: DragSlot,
    pub tokens: &'a ThemeTokens,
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
            && let Ok(mut tracker) = self.cursor_tracker.lock()
        {
            *tracker = *position;
        }
        if self.drag.load().is_none() {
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
        let Some(payload) = self.drag.load_full() else {
            return Vec::new();
        };
        let Some(pos) = cursor.position_in(bounds) else {
            return Vec::new();
        };
        let tokens = self.tokens;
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
mod tests;
