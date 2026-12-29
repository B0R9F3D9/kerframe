use std::sync::Arc;
use std::time::Instant;

use iced::advanced::graphics::geometry::Renderer as GeometryRenderer;
use iced::advanced::layout::{self, Layout};
use iced::advanced::widget::{Tree, Widget, tree};
use iced::advanced::{Clipboard, Renderer as _, Shell};
use iced::{Length, Point, Rectangle, Size, Theme, Vector};
use iced_wgpu::primitive::Renderer as PrimitiveRenderer;

use super::super::cards::{CardRef, CardSource};
use super::super::item_draw::{Inspection, InspectionInfo, asset_path, inspect_lines};
use super::{
    CardListModel, CardListWidget, ListLayout, ListState, Tooltip, scroll_offset, visible_range,
};
use crate::panes::browser::EntryKind;
use crate::protocol::Message;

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
        let list = ListLayout::new(node.bounds(), &self.model);
        let b = list.content;
        let state = _tree.state.downcast_mut::<ListState>();
        if state.render.get_mut().visual_key.is_none_or(|key| {
            key.width_bits != b.width.to_bits() || key.height_bits != b.height.to_bits()
        }) {
            state.visible_dirty = true;
        }
        scroll_offset(&self.model, state, list.max_scroll);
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
        let list = ListLayout::new(layout.bounds(), &self.model);
        let bounds = list.content;
        if bounds.width < 1.0 || bounds.height < 1.0 {
            return;
        }
        let state = tree.state.downcast_mut::<ListState>();
        let pos = cursor.position();
        let inside = pos.is_some_and(|point| bounds.contains(point));
        scroll_offset(&self.model, state, list.max_scroll);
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
        self.handle_tooltip_event(state, event, bounds, inside, shell);
        if self.handle_scrollbar_event(state, event, &list, layout.bounds(), cursor, shell) {
            return;
        }
        match event {
            iced::Event::Window(iced::window::Event::RedrawRequested(now)) => {
                self.handle_redraw(state, bounds, *now, shell);
            }
            iced::Event::Mouse(iced::mouse::Event::CursorMoved { .. }) => {
                Self::handle_cursor_moved(state, bounds, cursor, shell);
            }
            iced::Event::Mouse(iced::mouse::Event::CursorLeft) => {
                Self::handle_cursor_left(state, shell);
            }
            iced::Event::Mouse(iced::mouse::Event::WheelScrolled { delta }) => {
                Self::handle_wheel(state, delta, cursor, &list, layout.bounds(), shell);
            }
            iced::Event::Mouse(iced::mouse::Event::ButtonPressed(iced::mouse::Button::Left)) => {
                self.handle_left_press(state, bounds, cursor, shell);
            }
            iced::Event::Mouse(iced::mouse::Event::ButtonPressed(iced::mouse::Button::Right)) => {
                self.handle_right_press(state, bounds, cursor, shell);
            }
            iced::Event::Mouse(iced::mouse::Event::ButtonReleased(iced::mouse::Button::Left)) => {
                self.handle_release(state, bounds, layout.bounds(), cursor, shell);
            }
            iced::Event::Window(iced::window::Event::Unfocused)
            | iced::Event::Keyboard(iced::keyboard::Event::KeyPressed {
                key: iced::keyboard::Key::Named(iced::keyboard::key::Named::Escape),
                ..
            }) => {
                self.handle_cancel(state, shell);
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
        let list = ListLayout::new(layout.bounds(), &self.model);
        let (row, col, zone) = self.visual_hover(state, list.content)?;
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
        self.sync_render(state, list.content);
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
        let list = ListLayout::new(layout.bounds(), &self.model);
        let bounds = list.content;
        if bounds.width < 1.0 || bounds.height < 1.0 {
            return;
        }
        let state = tree.state.downcast_ref::<ListState>();
        list.draw_scrollbar(renderer, viewport, &self.model, state.scroll);
        let Some(clipped) = bounds.intersection(viewport) else {
            return;
        };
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
        });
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
