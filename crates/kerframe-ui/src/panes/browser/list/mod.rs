//! Virtualized card list widget shared by Explorer and the Media Pool.
//!
//! One custom widget owns scroll state, hover scrubbing and pointer gestures, paints rows via a
//! single Canvas geometry pass and uploads all visible thumbnails through one
//! `FilmstripPrimitive` backed by the browser's dedicated atlas.

mod drag_drop;
mod explorer;
mod interaction;
mod scrollbar;
mod widget;

use super::cards::{BrowserCardsService, CardRef, CardSource, PreviewKey, PreviewRequest};
use super::item_draw::InspectionInfo;
pub(crate) use super::item_draw::{
    asset_icon, asset_path, date, draw_text_line, file_size, grid_border, thumbnail_box,
};
use super::monitor::ScrubPacer;
use crate::gpu_primitives::BrowserFilmstripPrimitive;
use crate::panes::browser::cards;
use crate::panes::local_point;
pub(crate) use crate::protocol::DragPayload;
use crate::protocol::Message;
use iced::widget::canvas;
use iced::{Element, Fill, Length, Point, Rectangle};
use kerframe_core::{ArcSwapOption, AssetId, ProjectSnapshot};
use kerframe_design::theme::ThemeTokens;
use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

pub(crate) use drag_drop::{DragOverlay, DropTarget, TimelineDropTarget};
pub(crate) use explorer::ExplorerListModel;
pub(crate) use scrollbar::GUTTER_WIDTH;
pub(crate) use scrollbar::ListLayout;

pub(crate) const DRAG_THRESHOLD: f32 = 6.0;
pub(crate) const DOUBLE_CLICK_WINDOW: Duration = Duration::from_millis(450);
pub(crate) const WHEEL_LINE_PX: f32 = 60.0;
pub(crate) const TOOLTIP_OPEN_DELAY: Duration = Duration::from_millis(275);
pub(crate) const TOOLTIP_PREFETCH_DELAY: Duration = Duration::from_millis(60);
pub(crate) const TOOLTIP_HIGH_RES_DEBOUNCE: Duration = Duration::from_millis(200);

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
pub(crate) struct VisualKey {
    pub(crate) revision: u64,
    pub(crate) cards_version: u64,
    pub(crate) hover: Option<(usize, usize, u8)>,
    pub(crate) scroll_bits: u32,
    pub(crate) width_bits: u32,
    pub(crate) height_bits: u32,
}

#[derive(Clone, Copy)]
pub(crate) struct Tooltip {
    pub(crate) item: (usize, usize),
    pub(crate) due: Instant,
    pub(crate) prefetch_due: Instant,
    pub(crate) point: Point,
}
impl Tooltip {
    pub(crate) fn moved(
        previous: Option<Self>,
        item: (usize, usize),
        point: Point,
        now: Instant,
    ) -> Self {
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
pub(crate) struct RenderCache {
    pub(crate) tooltip_info: Option<Arc<InspectionInfo>>,
    pub(crate) primitive: BrowserFilmstripPrimitive,
    pub(crate) visual_key: Option<VisualKey>,
    pub(crate) tooltip_primitive: BrowserFilmstripPrimitive,
    pub(crate) tooltip_key: Option<(usize, usize, u8, u64)>,
    pub(crate) tooltip_info_key: Option<(usize, usize, u64)>,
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
pub(crate) struct ListState {
    pub(crate) render: RefCell<RenderCache>,
    pub(crate) scroll: f32,
    pub(crate) epoch: u64,
    pub(crate) content_revision: u64,
    pub(crate) hover: Option<(usize, usize, u8)>,

    pub(crate) geometry_cache: canvas::Cache,

    pub(crate) tooltip: Option<Tooltip>,
    pub(crate) tooltip_pacer: ScrubPacer,
    pub(crate) tooltip_request: Option<PreviewRequest>,
    pub(crate) tooltip_preview_item: Option<(usize, usize)>,
    pub(crate) tooltip_last_key: Option<PreviewKey>,
    pub(crate) tooltip_moved_at: Option<Instant>,
    pub(crate) displayed_picture: Option<(CardSource, cards::Picture)>,

    pub(crate) grab: Option<f32>,
    pub(crate) quiet_until: Option<Instant>,
    pub(crate) pending_cursor: Option<Option<Point>>,
    pub(crate) visible_due: Option<Instant>,
    pub(crate) visible_dirty: bool,
    pub(crate) press: Option<PressState>,
    pub(crate) dragging: bool,
    pub(crate) last_drag: Option<DragPayload>,
    pub(crate) last_click: Option<(Instant, usize, usize)>,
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
    fn invalidate_resized(&mut self, bounds: Rectangle) {
        if self.render.get_mut().visual_key.is_none_or(|key| {
            key.width_bits != bounds.width.to_bits() || key.height_bits != bounds.height.to_bits()
        }) {
            self.visible_dirty = true;
        }
    }

    fn cancel_tooltip_request(&mut self) {
        self.tooltip_pacer.reset();
        self.tooltip_request = None;
        self.tooltip_preview_item = None;
        self.tooltip_last_key = None;
        self.tooltip_moved_at = None;
    }
}

pub(crate) struct PressState {
    origin: Point,
    row: usize,
    col: usize,
    drag: Option<DragPayload>,
}

pub(crate) struct CardListWidget<'a, M> {
    model: M,
    pub(crate) revision: u64,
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

fn scroll_offset<M: CardListModel>(model: &M, state: &mut ListState, max: f32) {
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

fn hover_at<M: CardListModel>(
    model: &M,
    state: &ListState,
    bounds: Rectangle,
    pos: Point,
) -> Option<(usize, usize, u8)> {
    if !bounds.contains(pos) {
        return None;
    }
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

pub(super) fn card_theme_fingerprint(tokens: &ThemeTokens) -> u64 {
    let ui = &tokens.ui;
    let mut hash = tokens.ui_scale.to_bits() as u64;
    for color in [
        ui.bg_panel,
        ui.bg_surface,
        ui.bg_hover,
        ui.bg_base,
        ui.accent,
        ui.text_primary,
        ui.text_secondary,
        ui.text_muted,
        ui.danger,
        ui.border_subtle,
        ui.border_strong,
    ] {
        let packed = u32::from_be_bytes([color.r, color.g, color.b, color.a]);
        hash = hash.rotate_left(7) ^ u64::from(packed);
    }
    hash
}
