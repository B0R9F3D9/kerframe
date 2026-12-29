use std::sync::Arc;
use std::time::{Duration, Instant};

use iced::advanced::Shell;
use iced::{Point, Rectangle};

use kerframe_core::AssetKind;

use super::super::cards::{
    BrowserCardsService, CardRef, CardSource, PREVIEW_FAST_MAX_HEIGHT, PREVIEW_FAST_MAX_WIDTH,
    PreviewKey, Priority, TOOLTIP_PREVIEW_MAX_HEIGHT, TOOLTIP_PREVIEW_MAX_WIDTH, zone_target,
};
use super::super::item_draw::asset_path;
use super::super::monitor::Pace;
use super::{
    CardListModel, CardListWidget, DOUBLE_CLICK_WINDOW, DRAG_THRESHOLD, ListLayout, ListState,
    PressState, TOOLTIP_HIGH_RES_DEBOUNCE, Tooltip, VisualKey, WHEEL_LINE_PX, hover_at,
    local_point, ndc_rect, visible_range,
};
use crate::gpu_primitives::BrowserFilmstripPrimitive;
use crate::panes::browser::EntryKind;
use crate::protocol::Message;

impl<M: CardListModel> CardListWidget<'_, M> {
    pub(crate) fn visual_hover(
        &self,
        state: &ListState,
        bounds: Rectangle,
    ) -> Option<(usize, usize, u8)> {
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
    pub(crate) fn sync_render(&self, state: &ListState, bounds: Rectangle) {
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

    pub(crate) fn queue_visible(&self, state: &mut ListState, bounds: Rectangle) {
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

    pub(crate) fn full_preview_key(&self, row: usize, col: usize, zone: u8) -> Option<PreviewKey> {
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

    pub(crate) fn preview_keys(key: PreviewKey) -> (PreviewKey, PreviewKey, CardSource) {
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

    pub(crate) fn sync_tooltip_preview(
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

    pub(crate) fn request_hover(
        &self,
        state: &mut ListState,
        old_hover: Option<(usize, usize, u8)>,
    ) {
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

    pub(crate) fn handle_tooltip_event(
        &self,
        state: &mut ListState,
        event: &iced::Event,
        bounds: Rectangle,
        inside: bool,
        shell: &mut Shell<'_, Message>,
    ) {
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
    }

    pub(crate) fn handle_scrollbar_event(
        &self,
        state: &mut ListState,
        event: &iced::Event,
        list: &ListLayout,
        view_bounds: Rectangle,
        cursor: iced::mouse::Cursor,
        shell: &mut Shell<'_, Message>,
    ) -> bool {
        let pos = cursor.position();
        let mut scrollbar = false;
        match event {
            iced::Event::Mouse(iced::mouse::Event::ButtonPressed(iced::mouse::Button::Left))
                if !state.dragging =>
            {
                if let Some(offset) = pos.and_then(|p| list.grab_offset(p, state.scroll)) {
                    state.grab = Some(offset);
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
                return true;
            }
            _ => (),
        }
        let over_wheel = cursor.is_over(view_bounds)
            && matches!(
                event,
                iced::Event::Mouse(iced::mouse::Event::WheelScrolled { .. })
            );
        if !scrollbar && !over_wheel {
            return false;
        }
        state.pending_cursor = None;
        state.quiet_until = Some(Instant::now() + Duration::from_millis(100));
        state.tooltip = None;
        state.cancel_tooltip_request();
        if state.hover.take().is_some() {
            self.service.clear_hover();
        }
        shell.request_redraw();
        if !scrollbar {
            return false;
        }
        if let (Some(p), Some(offset)) = (pos, state.grab) {
            state.scroll = ((p.y - list.content.y - offset) / list.travel().max(1.)).clamp(0., 1.)
                * list.max_scroll;
        }
        state.visible_dirty = true;
        state.visible_due = Some(Instant::now() + BrowserCardsService::visible_debounce());
        shell.capture_event();
        true
    }

    pub(crate) fn handle_redraw(
        &self,
        state: &mut ListState,
        bounds: Rectangle,
        now: Instant,
        shell: &mut Shell<'_, Message>,
    ) {
        self.sync_visible_for_redraw(state, bounds, now, shell);
        self.process_pending_cursor(state, bounds, now, shell);
        self.sync_tooltip_redraw(state, bounds, now, shell);
    }

    pub(crate) fn sync_visible_for_redraw(
        &self,
        state: &mut ListState,
        bounds: Rectangle,
        now: Instant,
        shell: &mut Shell<'_, Message>,
    ) {
        if let Some(due) = state.visible_due {
            if now >= due {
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
    }

    pub(crate) fn process_pending_cursor(
        &self,
        state: &mut ListState,
        bounds: Rectangle,
        now: Instant,
        shell: &mut Shell<'_, Message>,
    ) {
        if let Some(due) = state.quiet_until
            && due > now
            && state.pending_cursor.is_some()
            && state.press.is_none()
        {
            shell.request_redraw_at(due);
            return;
        }
        let Some(pending) = state.pending_cursor.take() else {
            return;
        };
        let Some(point) = pending else {
            if !state.dragging
                && self.drag_slot.load().is_none()
                && let Some(old) = state.hover.take()
            {
                self.request_hover(state, Some(old));
            }
            return;
        };
        if self.start_drag_if_moved(state, point)
            || state.dragging
            || self.drag_slot.load().is_some()
        {
            return;
        }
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

    pub(crate) fn start_drag_if_moved(&self, state: &mut ListState, point: Point) -> bool {
        let Some(press) = state.press.as_ref() else {
            return false;
        };
        if state.dragging || press.origin.distance(point) < DRAG_THRESHOLD {
            return false;
        }
        let Some(payload) = press.drag.clone() else {
            return false;
        };
        state.last_drag = Some(payload.clone());
        self.drag_slot.store(Some(Arc::new(payload)));
        state.dragging = true;
        state.press = None;
        state.hover = None;
        self.service.clear_hover();
        true
    }

    pub(crate) fn sync_tooltip_redraw(
        &self,
        state: &mut ListState,
        bounds: Rectangle,
        now: Instant,
        shell: &mut Shell<'_, Message>,
    ) {
        if let Some(t) = state.tooltip
            && now < t.due
        {
            shell.request_redraw_at(t.due);
        }
        let Some(tooltip) = state.tooltip else {
            return;
        };
        if now < tooltip.prefetch_due {
            shell.request_redraw_at(tooltip.prefetch_due);
            return;
        }
        let target = state
            .hover
            .filter(|(row, col, _)| (*row, *col) == tooltip.item)
            .or_else(|| {
                hover_at(&self.model, state, bounds, tooltip.point)
                    .filter(|(row, col, _)| (*row, *col) == tooltip.item)
            });
        if let Some((row, col, zone)) = target
            && let Some(next) = self.sync_tooltip_preview(state, row, col, zone, now)
            && next > now
        {
            shell.request_redraw_at(next);
        }
    }

    pub(crate) fn handle_cursor_moved(
        state: &mut ListState,
        bounds: Rectangle,
        cursor: iced::mouse::Cursor,
        shell: &mut Shell<'_, Message>,
    ) {
        let pos = cursor.position();
        let inside = pos.is_some_and(|point| bounds.contains(point));
        if inside
            || state.pending_cursor.is_some()
            || state.hover.is_some()
            || state.press.is_some()
        {
            state.pending_cursor = Some(pos);
            if inside {
                shell.capture_event();
            }
            shell.request_redraw();
        }
    }

    pub(crate) fn handle_cursor_left(state: &mut ListState, shell: &mut Shell<'_, Message>) {
        if state.hover.is_some() || state.press.is_some() {
            state.pending_cursor = Some(None);
            shell.request_redraw();
        }
    }

    pub(crate) fn handle_wheel(
        state: &mut ListState,
        delta: &iced::mouse::ScrollDelta,
        cursor: iced::mouse::Cursor,
        list: &ListLayout,
        view_bounds: Rectangle,
        shell: &mut Shell<'_, Message>,
    ) {
        let Some(point) = cursor.position() else {
            return;
        };
        if !view_bounds.contains(point) {
            return;
        }
        let dy = match delta {
            iced::mouse::ScrollDelta::Lines { y, .. } => *y * WHEEL_LINE_PX,
            iced::mouse::ScrollDelta::Pixels { y, .. } => *y,
        };
        let old = state.scroll;
        state.scroll = (state.scroll - dy).clamp(0.0, list.max_scroll);
        if state.scroll != old {
            state.visible_dirty = true;
            state.visible_due = Some(Instant::now() + BrowserCardsService::visible_debounce());
            shell.request_redraw();
        }
        shell.capture_event();
    }

    pub(crate) fn handle_left_press(
        &self,
        state: &mut ListState,
        bounds: Rectangle,
        cursor: iced::mouse::Cursor,
        shell: &mut Shell<'_, Message>,
    ) {
        let pos = cursor.position();
        let inside = pos.is_some_and(|point| bounds.contains(point));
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

    pub(crate) fn handle_right_press(
        &self,
        state: &ListState,
        bounds: Rectangle,
        cursor: iced::mouse::Cursor,
        shell: &mut Shell<'_, Message>,
    ) {
        let pos = cursor.position();
        let inside = pos.is_some_and(|point| bounds.contains(point));
        let Some(point) = pos else {
            return;
        };
        if !inside {
            return;
        }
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

    pub(crate) fn handle_release(
        &self,
        state: &mut ListState,
        bounds: Rectangle,
        view_bounds: Rectangle,
        cursor: iced::mouse::Cursor,
        shell: &mut Shell<'_, Message>,
    ) {
        if state.dragging {
            state.dragging = false;
            state.press = None;
            state.last_drag = None;
            if cursor.is_over(view_bounds) {
                self.drag_slot.store(None);
            }
            shell.request_redraw();
            return;
        }
        let Some(press) = state.press.take() else {
            return;
        };
        let pos = cursor.position();
        let inside = pos.is_some_and(|point| bounds.contains(point));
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

    pub(crate) fn handle_cancel(&self, state: &mut ListState, shell: &mut Shell<'_, Message>) {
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
}
