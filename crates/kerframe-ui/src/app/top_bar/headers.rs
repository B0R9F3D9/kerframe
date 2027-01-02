//! Track-header widgets and project-bar controls.

use super::{
    ActiveInteractiveEdit, Alignment, App, Arc, C, Element, Fill, HexColor, InteractiveEditKind, K,
    Length, Message, P, PaletteColor, Point, PreviewController, Rectangle, Size, Theme,
    ThemeTokens, TrackId, TrackKind, button, button_ghost, canvas, container, fonts, mouse,
    panel_container, row, space, style, text, text_input,
};
use crate::app::controls::scrolled_right_click_area;
use crate::panes::timeline::TrackLayout;
use crate::panes::timeline::display_order;
use iced::widget::column;
use kerframe_design::icons::Icon;
use kerframe_design::widgets::controls::add_button;

pub(in crate::app) const HEADERS_WIDTH: f32 = 206.0;
pub(crate) const GAIN_SLIDER_WIDTH: f32 = 112.0;
pub(crate) const GAIN_SLIDER_HEIGHT: f32 = 18.0;

pub(in crate::app) fn track_name_input_id(track_id: &TrackId) -> iced::widget::Id {
    iced::widget::Id::from(format!("track-name:{}", track_id.as_str()))
}

pub(crate) fn gain_db_label(value: f32) -> String {
    if value <= -95.5 {
        "-96 dB".to_owned()
    } else if value.round() == 0.0 {
        "0 dB".to_owned()
    } else {
        format!("{value:+.0} dB")
    }
}

pub(crate) struct RenameFocusArea<'a> {
    content: Element<'a, Message>,
    target_id: iced::widget::Id,
    on_focus: Message,
    on_blur: Message,
}

pub(crate) struct FocusProbe<'a> {
    target: &'a iced::widget::Id,
    focused: bool,
}

impl iced::advanced::widget::Operation for FocusProbe<'_> {
    fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn iced::advanced::widget::Operation)) {
        operate(self);
    }

    fn focusable(
        &mut self,
        id: Option<&iced::widget::Id>,
        _bounds: Rectangle,
        state: &mut dyn iced::advanced::widget::operation::Focusable,
    ) {
        if id == Some(self.target) {
            self.focused = state.is_focused();
        }
    }
}

impl<'a> iced::advanced::Widget<Message, Theme, iced::Renderer> for RenameFocusArea<'a> {
    fn tag(&self) -> iced::advanced::widget::tree::Tag {
        iced::advanced::widget::tree::Tag::stateless()
    }

    fn state(&self) -> iced::advanced::widget::tree::State {
        iced::advanced::widget::tree::State::None
    }

    fn children(&self) -> Vec<iced::advanced::widget::Tree> {
        vec![iced::advanced::widget::Tree::new(&self.content)]
    }

    fn diff(&self, tree: &mut iced::advanced::widget::Tree) {
        tree.diff_children(std::slice::from_ref(&self.content));
    }

    fn size(&self) -> Size<Length> {
        self.content.as_widget().size()
    }

    fn layout(
        &mut self,
        tree: &mut iced::advanced::widget::Tree,
        renderer: &iced::Renderer,
        limits: &iced::advanced::layout::Limits,
    ) -> iced::advanced::layout::Node {
        self.content
            .as_widget_mut()
            .layout(&mut tree.children[0], renderer, limits)
    }

    fn operate(
        &mut self,
        tree: &mut iced::advanced::widget::Tree,
        layout: iced::advanced::Layout<'_>,
        renderer: &iced::Renderer,
        operation: &mut dyn iced::advanced::widget::Operation,
    ) {
        self.content
            .as_widget_mut()
            .operate(&mut tree.children[0], layout, renderer, operation);
    }

    fn update(
        &mut self,
        tree: &mut iced::advanced::widget::Tree,
        event: &iced::Event,
        layout: iced::advanced::Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &iced::Renderer,
        clipboard: &mut dyn iced::advanced::Clipboard,
        shell: &mut iced::advanced::Shell<'_, Message>,
        viewport: &Rectangle,
    ) {
        let observe_focus = matches!(
            event,
            iced::Event::Mouse(mouse::Event::ButtonPressed(_) | mouse::Event::ButtonReleased(_))
                | iced::Event::Keyboard(_)
                | iced::Event::Window(iced::window::Event::Unfocused)
        );
        let focus_state = |content: &mut Element<'_, Message>,
                           tree: &mut iced::advanced::widget::Tree| {
            let mut probe = FocusProbe {
                target: &self.target_id,
                focused: false,
            };
            content
                .as_widget_mut()
                .operate(&mut tree.children[0], layout, renderer, &mut probe);
            probe.focused
        };
        let before = observe_focus && focus_state(&mut self.content, tree);
        self.content.as_widget_mut().update(
            &mut tree.children[0],
            event,
            layout,
            cursor,
            renderer,
            clipboard,
            shell,
            viewport,
        );
        let mut after = observe_focus && focus_state(&mut self.content, tree);
        let outside_press = matches!(event, iced::Event::Mouse(mouse::Event::ButtonPressed(_)))
            && cursor.position_over(layout.bounds()).is_none();
        let window_unfocused = matches!(event, iced::Event::Window(iced::window::Event::Unfocused));
        if after && (outside_press || window_unfocused) {
            let mut unfocus = iced::advanced::widget::operation::focusable::unfocus::<()>();
            self.content.as_widget_mut().operate(
                &mut tree.children[0],
                layout,
                renderer,
                &mut unfocus,
            );
            after = false;
        }
        if !before && after {
            shell.publish(self.on_focus.clone());
        } else if before && !after {
            shell.publish(self.on_blur.clone());
        }
    }

    fn mouse_interaction(
        &self,
        tree: &iced::advanced::widget::Tree,
        layout: iced::advanced::Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &iced::Renderer,
    ) -> mouse::Interaction {
        self.content.as_widget().mouse_interaction(
            &tree.children[0],
            layout,
            cursor,
            viewport,
            renderer,
        )
    }

    fn draw(
        &self,
        tree: &iced::advanced::widget::Tree,
        renderer: &mut iced::Renderer,
        theme: &Theme,
        style: &iced::advanced::renderer::Style,
        layout: iced::advanced::Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        self.content.as_widget().draw(
            &tree.children[0],
            renderer,
            theme,
            style,
            layout,
            cursor,
            viewport,
        );
    }

    fn overlay<'b>(
        &'b mut self,
        tree: &'b mut iced::advanced::widget::Tree,
        layout: iced::advanced::Layout<'b>,
        renderer: &iced::Renderer,
        viewport: &Rectangle,
        translation: iced::Vector,
    ) -> Option<iced::advanced::overlay::Element<'b, Message, Theme, iced::Renderer>> {
        self.content.as_widget_mut().overlay(
            &mut tree.children[0],
            layout,
            renderer,
            viewport,
            translation,
        )
    }
}

pub(crate) fn tracked_rename_input<'a>(
    content: Element<'a, Message>,
    target_id: iced::widget::Id,
    track_id: &TrackId,
) -> Element<'a, Message> {
    Element::new(RenameFocusArea {
        content,
        target_id,
        on_focus: Message::RenameFocus {
            track_id: track_id.clone(),
            focused: true,
        },
        on_blur: Message::RenameFocus {
            track_id: track_id.clone(),
            focused: false,
        },
    })
}

pub(crate) struct GainSliderProgram {
    pub(crate) track_id: TrackId,
    pub(crate) value: f32,
    pub(crate) tokens: ThemeTokens,
    pub(crate) controller: Arc<PreviewController>,
    pub(crate) identity: u64,
    pub(crate) revision: u64,
    pub(crate) on_preview: Arc<dyn Fn(&TrackId, f32) + Send + Sync>,
    pub(crate) on_cancel: Arc<dyn Fn(&TrackId) + Send + Sync>,
}

#[derive(Default)]
pub(crate) struct GainSliderState {
    track_id: Option<TrackId>,
    drag: Option<f32>,
    origin: Option<f32>,
    pending: Option<Point>,
    token: Option<ActiveInteractiveEdit>,
}

impl GainSliderProgram {
    fn sync_state(&self, state: &mut GainSliderState) {
        if state.track_id.as_ref() != Some(&self.track_id) {
            if let Some(token) = state.token.take() {
                self.controller.finish_move_edit(token, false);
                (self.on_cancel)(&self.track_id);
            }
            *state = GainSliderState {
                track_id: Some(self.track_id.clone()),
                ..GainSliderState::default()
            };
        }
    }

    fn value_at(&self, bounds: Rectangle, position: Point) -> f32 {
        let scale = self.tokens.ui_scale;
        let rail_left = bounds.x + 2. * scale;
        let rail_width = 54. * scale;
        let ratio = ((position.x - rail_left) / rail_width.max(1.0)).clamp(0., 1.);
        -96. + ratio * 120.
    }

    fn apply_pending(&self, state: &mut GainSliderState, bounds: Rectangle) {
        let Some(position) = state.pending.take() else {
            return;
        };
        let value = self.value_at(bounds, position);
        let current = state.drag.unwrap_or(self.value);
        if (value - current).abs() > 0.01 {
            state.drag = Some(value);
            (self.on_preview)(&self.track_id, value);
        }
    }
}

impl canvas::Program<Message> for GainSliderProgram {
    type State = GainSliderState;

    fn update(
        &self,
        state: &mut Self::State,
        event: &canvas::Event,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> Option<canvas::Action<Message>> {
        self.sync_state(state);
        match event {
            canvas::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
                let position = cursor.position_in(bounds)?;
                let token = self.controller.begin_interactive_edit(
                    InteractiveEditKind::TrackGainDrag,
                    self.identity,
                    self.revision,
                );
                state.token = self.controller.is_edit_active(token).then_some(token);
                state.origin = Some(self.value);
                state.drag = Some(self.value);
                state.pending = Some(Point::new(bounds.x + position.x, bounds.y + position.y));
                Some(canvas::Action::request_redraw().and_capture())
            }
            canvas::Event::Mouse(mouse::Event::CursorMoved { position })
                if state.drag.is_some() =>
            {
                state.pending = Some(*position);
                Some(canvas::Action::request_redraw().and_capture())
            }
            canvas::Event::Window(iced::window::Event::RedrawRequested(_)) => {
                self.apply_pending(state, bounds);
                None
            }
            canvas::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) => {
                let mut value = state.drag.take()?;
                if let Some(pending) = state.pending.take() {
                    let computed = self.value_at(bounds, pending);
                    if (computed - value).abs() > 0.01 {
                        value = computed;
                        (self.on_preview)(&self.track_id, value);
                    }
                }
                let origin = state.origin.take().unwrap_or(self.value);
                let token = state.token.take();
                if (value - origin).abs() > 0.01 {
                    if let Some(token) = token {
                        self.controller.finish_move_edit(token, false);
                    }
                    return Some(
                        canvas::Action::publish(Message::CommitTrackGain {
                            track_id: self.track_id.clone(),
                            gain_db: value,
                        })
                        .and_capture(),
                    );
                }
                (self.on_cancel)(&self.track_id);
                if let Some(token) = token {
                    self.controller.finish_move_edit(token, false);
                }
                Some(canvas::Action::request_redraw().and_capture())
            }
            canvas::Event::Keyboard(iced::keyboard::Event::KeyPressed {
                key: iced::keyboard::Key::Named(iced::keyboard::key::Named::Escape),
                ..
            })
            | canvas::Event::Window(iced::window::Event::Unfocused)
                if state.drag.is_some() || state.origin.is_some() =>
            {
                state.drag = None;
                state.origin = None;
                state.pending = None;
                (self.on_cancel)(&self.track_id);
                if let Some(token) = state.token.take() {
                    self.controller.finish_move_edit(token, false);
                }
                Some(canvas::Action::request_redraw().and_capture())
            }
            _ => None,
        }
    }

    fn mouse_interaction(
        &self,
        state: &Self::State,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> mouse::Interaction {
        if state.drag.is_some() || cursor.is_over(bounds) {
            mouse::Interaction::ResizingHorizontally
        } else {
            mouse::Interaction::None
        }
    }

    fn draw(
        &self,
        state: &Self::State,
        renderer: &iced::Renderer,
        _theme: &Theme,
        bounds: Rectangle,
        _cursor: mouse::Cursor,
    ) -> Vec<canvas::Geometry> {
        let mut frame = canvas::Frame::new(renderer, bounds.size());
        let scale = self.tokens.ui_scale;
        let value = state
            .drag
            .or_else(|| state.track_id.as_ref().map(|_| self.value))
            .unwrap_or(self.value);
        let ratio = ((value + 96.) / 120.).clamp(0., 1.);
        let rail_left = 2. * scale;
        let rail_width = 54. * scale;
        let center_y = bounds.height * 0.5;
        frame.fill_rectangle(
            Point::new(rail_left, center_y - 1.5 * scale),
            Size::new(rail_width, 3. * scale),
            self.tokens.ui.bg_hover.to_iced(),
        );
        frame.fill_rectangle(
            Point::new(rail_left, center_y - 1.5 * scale),
            Size::new(rail_width * ratio, 3. * scale),
            self.tokens.ui.accent.to_iced(),
        );
        let handle = canvas::Path::circle(
            Point::new(rail_left + rail_width * ratio, center_y),
            self.tokens.metrics.radius_sm * scale,
        );
        frame.fill(&handle, self.tokens.ui.accent.to_iced());
        let text = gain_db_label(value);
        let mut label = canvas::Text::from(text);
        let line_height = style::FONT_HUD * scale * 1.2;
        label.position = Point::new(60. * scale, ((bounds.height - line_height) * 0.5).max(0.0));
        label.size = (style::FONT_HUD * scale).into();
        label.font = fonts::GEIST_MONO;
        label.color = if state.drag.is_some() {
            self.tokens.ui.text_primary.to_iced()
        } else {
            self.tokens.ui.text_secondary.to_iced()
        };
        frame.fill_text(label);
        vec![frame.into_geometry()]
    }
}

pub(crate) struct HeightHandleProgram {
    pub(crate) track_id: TrackId,
    pub(crate) height: f32,
    pub(crate) tokens: ThemeTokens,
}

#[derive(Default)]
pub(crate) struct HeightHandleState {
    pub(crate) drag: Option<(f32, f32)>,
    pub(crate) preview: Option<f32>,
    hovered: bool,
}

impl canvas::Program<Message> for HeightHandleProgram {
    type State = HeightHandleState;

    fn update(
        &self,
        state: &mut Self::State,
        event: &canvas::Event,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> Option<canvas::Action<Message>> {
        let scale = if self.tokens.ui_scale > 0.0 {
            self.tokens.ui_scale
        } else {
            1.0
        };
        match event {
            canvas::Event::Mouse(mouse::Event::CursorMoved { position }) => {
                if let Some((start_y, start_height)) = state.drag {
                    let next = (start_height + (position.y - start_y) / scale).clamp(36.0, 180.0);
                    state.preview = Some(next);
                    return Some(canvas::Action::request_redraw().and_capture());
                }
                let hovered = cursor.is_over(bounds);
                if hovered != state.hovered {
                    state.hovered = hovered;
                    return Some(canvas::Action::request_redraw());
                }
                None
            }
            canvas::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
                let position = cursor.position_over(bounds)?;
                state.drag = Some((position.y, self.height));
                state.preview = Some(self.height);
                Some(canvas::Action::request_redraw().and_capture())
            }
            canvas::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) => {
                let (start_y, start_height) = state.drag.take()?;
                let final_height = match cursor.position() {
                    Some(position) => {
                        (start_height + (position.y - start_y) / scale).clamp(36.0, 180.0)
                    }
                    None => state.preview.unwrap_or(start_height).clamp(36.0, 180.0),
                };
                state.preview = None;
                if (final_height - self.height).abs() > 0.5 {
                    return Some(
                        canvas::Action::publish(Message::SetTrackHeight {
                            track_id: self.track_id.clone(),
                            height: final_height,
                        })
                        .and_capture(),
                    );
                }
                Some(canvas::Action::request_redraw().and_capture())
            }
            canvas::Event::Keyboard(iced::keyboard::Event::KeyPressed {
                key: iced::keyboard::Key::Named(iced::keyboard::key::Named::Escape),
                ..
            })
            | canvas::Event::Window(iced::window::Event::Unfocused)
                if state.drag.is_some() =>
            {
                state.drag = None;
                state.preview = None;
                Some(canvas::Action::request_redraw().and_capture())
            }
            _ => None,
        }
    }

    fn mouse_interaction(
        &self,
        state: &Self::State,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> mouse::Interaction {
        if state.drag.is_some() || state.hovered || cursor.is_over(bounds) {
            mouse::Interaction::ResizingVertically
        } else {
            mouse::Interaction::None
        }
    }

    fn draw(
        &self,
        state: &Self::State,
        renderer: &iced::Renderer,
        _theme: &Theme,
        bounds: Rectangle,
        _cursor: mouse::Cursor,
    ) -> Vec<canvas::Geometry> {
        let mut frame = canvas::Frame::new(renderer, bounds.size());
        let active = state.drag.is_some() || state.hovered;
        let thickness = self.tokens.metrics.border_width * if active { 2.0 } else { 1.0 };
        frame.fill_rectangle(
            Point::new(0.0, (bounds.height - thickness).max(0.0)),
            Size::new(bounds.width, thickness),
            if active {
                self.tokens.ui.border_strong.to_iced()
            } else {
                self.tokens.ui.border_subtle.to_iced()
            },
        );
        if let Some(preview) = state.preview
            && state.drag.is_some()
        {
            let scale = if self.tokens.ui_scale > 0.0 {
                self.tokens.ui_scale
            } else {
                1.0
            };
            let label = format!("{preview:.0} px");
            let box_size = Size::new(54. * scale, 16. * scale);
            let x = (bounds.width - box_size.width - 2. * scale).max(0.0);
            let y = -(box_size.height + 2. * scale);
            frame.fill_rectangle(
                Point::new(x, y),
                box_size,
                self.tokens.nle.badge_bg.to_iced(),
            );
            let mut text = canvas::Text::from(label);
            text.position = Point::new(x + 4. * scale, y + 2. * scale);
            text.size = (style::FONT_HUD * scale).into();
            text.font = fonts::GEIST_MONO;
            text.color = self.tokens.ui.text_primary.to_iced();
            frame.fill_text(text);
        }
        vec![frame.into_geometry()]
    }
}

impl App {
    pub(in crate::app) fn headers_width(&self) -> f32 {
        HEADERS_WIDTH * self.tokens.ui_scale
    }

    pub(in crate::app) fn headers_footer(&self) -> Element<'_, Message> {
        let s = self.tokens.ui_scale;
        container(
            row![
                add_button(&self.tokens, "Video", Message::AddTrack(TrackKind::Video)),
                add_button(&self.tokens, "Audio", Message::AddTrack(TrackKind::Audio)),
                add_button(
                    &self.tokens,
                    "Text",
                    Message::AddTrack(TrackKind::OverlayText)
                ),
            ]
            .spacing(3. * s)
            .align_y(Alignment::Center),
        )
        .width(Fill)
        .padding([4. * s, 5. * s])
        .style(|_| container::Style {
            background: Some(self.tokens.ui.bg_panel.to_iced().into()),
            ..panel_container(&self.tokens)
        })
        .into()
    }

    pub(in crate::app) fn headers(&self) -> Element<'_, Message> {
        let viewport = self
            .with_track_heights(&self.timeline_view.viewport(1.0))
            .without_ruler();
        let layout = TrackLayout::new(&viewport, self.tokens.ui_scale);
        let s = layout.scale;
        let mut rows = column![];
        let palette = [
            (C::Blue, self.tokens.nle.track_color(PaletteColor::Blue)),
            (C::Teal, self.tokens.nle.track_color(PaletteColor::Teal)),
            (C::Green, self.tokens.nle.track_color(PaletteColor::Green)),
            (C::Yellow, self.tokens.nle.track_color(PaletteColor::Yellow)),
            (C::Orange, self.tokens.nle.track_color(PaletteColor::Orange)),
            (C::Purple, self.tokens.nle.track_color(PaletteColor::Purple)),
            (C::Red, self.tokens.nle.track_color(PaletteColor::Red)),
            (C::Gray, self.tokens.nle.track_color(PaletteColor::Gray)),
        ];
        let project = self.snapshot.project();
        for track_index in display_order(project) {
            rows = rows.push(self.track_header_row(track_index, &layout, &palette, s));
        }
        container(rows)
            .clip(true)
            .width(Length::Fixed(self.headers_width()))
            .height(Fill)
            .style(|_| container::Style {
                background: Some(self.tokens.ui.bg_panel.to_iced().into()),
                ..panel_container(&self.tokens)
            })
            .into()
    }

    fn track_header_row<'a>(
        &'a self,
        track_index: usize,
        layout: &TrackLayout,
        palette: &[(C, HexColor); 8],
        s: f32,
    ) -> Element<'a, Message> {
        let project = self.snapshot.project();
        let t = &project.timeline.tracks[track_index];
        let prefix = match t.kind {
            K::Video => "V",
            K::Audio => "A",
            K::OverlayText => "T",
        };
        let count = project.timeline.tracks[..=track_index]
            .iter()
            .filter(|track| track.kind == t.kind)
            .count();
        let (marker, next) = self.track_header_palette(t, palette);
        let name = self
            .rename
            .as_ref()
            .filter(|(k, _)| k == &t.id)
            .map_or(t.name.as_str(), |(_, v)| v);
        let row_height = layout.track_height_at(track_index);
        let handle_height = 4. * s;
        let header_height = (row_height - handle_height).max(0.0);
        let compact = header_height < 44. * s;
        let input = self.track_name_editor(t, name, s);
        let input = tracked_rename_input(input, track_name_input_id(&t.id), &t.id);
        let color_marker = container(space())
            .width(Length::Fixed(3. * s))
            .height(Length::Fixed(16. * s))
            .style(move |_| container::Style {
                background: Some(marker.to_iced().into()),
                ..container::Style::default()
            })
            .into();
        let has_fx = !t.audio_effects.is_empty() || t.ducking.is_some();
        let fx = container(
            text(if has_fx { "fx" } else { "" })
                .size(style::FONT_HUD * s)
                .font(fonts::GEIST_MONO)
                .color(self.tokens.ui.warning.to_iced()),
        )
        .width(Length::Fixed(14. * s))
        .align_x(Alignment::Center)
        .into();
        let id_button = self.track_id_button(t, format!("{prefix}{count}"), marker, next, s);
        let lock = self.compact_icon(
            if t.locked { Icon::Lock } else { Icon::LockOpen },
            t.locked,
            Message::Property(Box::new(P::TrackLocked {
                track_id: t.id.clone(),
                locked: !t.locked,
            })),
        );
        let (audio_buttons, gain) = self.track_audio_controls(t, compact, s);
        let header = self.track_header_cell(TrackHeaderParts {
            track: t,
            color_marker,
            id_button,
            input,
            fx,
            lock,
            audio_buttons,
            gain,
            compact,
            header_height,
            s,
        });
        let handle = self.track_height_handle(t, handle_height);
        let divider = if layout.track_heights.divider(track_index) {
            2. * s
        } else {
            0.
        };
        let rule = container(space())
            .height(divider)
            .width(Fill)
            .style(|_| container::Style {
                background: Some(self.tokens.ui.border_strong.to_iced().into()),
                ..Default::default()
            });
        let row_content = column![
            rule,
            container(header).clip(true).height(header_height - divider),
            handle
        ]
        .width(Fill)
        .height(Length::Fixed(row_height));
        let menu_id = t.id.clone();
        scrolled_right_click_area(layout.track_top(track_index), row_content, move |point| {
            Message::Menu(point, None, Some(menu_id.clone()), 0)
        })
    }

    fn track_height_handle<'a>(
        &'a self,
        track: &kerframe_core::Track,
        handle_height: f32,
    ) -> Element<'a, Message> {
        canvas(HeightHandleProgram {
            track_id: track.id.clone(),
            height: self.track_height(&track.id),
            tokens: self.tokens.clone(),
        })
        .width(Fill)
        .height(Length::Fixed(handle_height))
        .into()
    }

    fn track_header_palette(
        &self,
        track: &kerframe_core::Track,
        palette: &[(C, HexColor); 8],
    ) -> (HexColor, Option<C>) {
        let index = palette
            .iter()
            .position(|(color, _)| Some(color) == track.color.as_ref());
        let marker = index.map_or(self.tokens.ui.text_muted, |i| palette[i].1);
        let next = palette.get(index.map_or(0, |i| i + 1)).map(|(c, _)| *c);
        (marker, next)
    }

    fn track_name_editor<'a>(
        &'a self,
        track: &'a kerframe_core::Track,
        name: &str,
        s: f32,
    ) -> Element<'a, Message> {
        let track_id = track.id.clone();
        let track_name = name.to_owned();
        let submit_track_id = track.id.clone();
        text_input("Track", name)
            .id(track_name_input_id(&track.id))
            .size(style::FONT_CONTROL * s)
            .padding([2. * s, 4. * s])
            .on_input(move |v| Message::Rename(track_id.clone(), v))
            .on_submit(Message::Property(Box::new(P::TrackName {
                track_id: submit_track_id,
                name: track_name,
            })))
            .style(|_, status| {
                let focused = matches!(status, text_input::Status::Focused { .. });
                let mut appearance = style::input_text(&self.tokens, focused);
                if matches!(status, text_input::Status::Active) {
                    appearance.background = self.tokens.ui.bg_panel.to_iced().into();
                    appearance.border = iced::Border::default();
                }
                appearance
            })
            .into()
    }

    fn track_id_button<'a>(
        &'a self,
        track: &'a kerframe_core::Track,
        label: String,
        marker: HexColor,
        next: Option<C>,
        s: f32,
    ) -> Element<'a, Message> {
        button(
            container(
                text(label)
                    .color(marker.to_iced())
                    .size(style::FONT_CONTROL * s)
                    .font(fonts::GEIST_MONO),
            )
            .height(Fill)
            .align_y(Alignment::Center),
        )
        .height(Length::Fixed(style::COMPACT_HEIGHT * s))
        .padding([0., 4. * s])
        .style(|_, st| button_ghost(&self.tokens, st))
        .on_press(Message::Property(Box::new(P::TrackColor {
            track_id: track.id.clone(),
            color: next,
        })))
        .into()
    }

    fn track_audio_controls<'a>(
        &'a self,
        track: &'a kerframe_core::Track,
        compact: bool,
        s: f32,
    ) -> (Vec<Element<'a, Message>>, Option<Element<'a, Message>>) {
        let mut buttons = Vec::new();
        if track.kind != K::Audio {
            return (buttons, None);
        }
        buttons.push(self.compact_button(
            "M",
            track.mute,
            Message::Property(Box::new(P::TrackMute {
                track_id: track.id.clone(),
                mute: !track.mute,
            })),
        ));
        buttons.push(self.compact_button(
            "S",
            track.solo,
            Message::Property(Box::new(P::TrackSolo {
                track_id: track.id.clone(),
                solo: !track.solo,
            })),
        ));
        if compact {
            return (buttons, None);
        }
        let transport = Arc::clone(&self.transport);
        let transport_cancel = Arc::clone(&self.transport);
        let gain = Some(
            canvas(GainSliderProgram {
                track_id: track.id.clone(),
                value: track.gain_db,
                tokens: self.tokens.clone(),
                controller: Arc::clone(&self.preview_controller),
                identity: self.snapshot.identity(),
                revision: self.snapshot.revision(),
                on_preview: Arc::new(move |track_id, gain_db| {
                    transport.preview_track_gain(track_id, gain_db);
                }),
                on_cancel: Arc::new(move |track_id| {
                    let _ = track_id;
                    transport_cancel.clear_track_gain_preview();
                }),
            })
            .width(Length::Fixed(GAIN_SLIDER_WIDTH * s))
            .height(Length::Fixed(GAIN_SLIDER_HEIGHT * s))
            .into(),
        );
        (buttons, gain)
    }

    fn track_header_cell<'a>(&'a self, parts: TrackHeaderParts<'a>) -> Element<'a, Message> {
        let TrackHeaderParts {
            track,
            color_marker,
            id_button,
            input,
            fx,
            lock,
            audio_buttons,
            gain,
            compact,
            header_height,
            s,
        } = parts;
        if compact {
            let mut compact_row = row![color_marker, id_button, container(input).width(Fill)];
            if track.kind != K::Audio {
                compact_row = compact_row.push(fx);
            }
            compact_row = compact_row.push(lock);
            if track.kind == K::Audio {
                for button in audio_buttons {
                    compact_row = compact_row.push(button);
                }
            } else {
                compact_row = compact_row.push(self.compact_icon(
                    if track.hidden {
                        Icon::EyeOff
                    } else {
                        Icon::Eye
                    },
                    track.hidden,
                    Message::Property(Box::new(P::TrackHidden {
                        track_id: track.id.clone(),
                        hidden: !track.hidden,
                    })),
                ));
            }
            return container(
                compact_row
                    .align_y(Alignment::Center)
                    .spacing(2. * s)
                    .width(Fill),
            )
            .padding([0., 4. * s])
            .width(Fill)
            .height(Length::Fixed(header_height))
            .center_y(Length::Fixed(header_height))
            .into();
        }
        let title = row![color_marker, id_button, container(input).width(Fill), fx,]
            .align_y(Alignment::Center)
            .spacing(3. * s)
            .width(Fill);
        let mut buttons = row![lock].align_y(Alignment::Center).spacing(3. * s);
        for button in audio_buttons {
            buttons = buttons.push(button);
        }
        if let Some(gain) = gain {
            buttons = buttons.push(gain);
        }
        if track.kind != K::Audio {
            buttons = buttons.push(self.compact_icon(
                if track.hidden {
                    Icon::EyeOff
                } else {
                    Icon::Eye
                },
                track.hidden,
                Message::Property(Box::new(P::TrackHidden {
                    track_id: track.id.clone(),
                    hidden: !track.hidden,
                })),
            ));
        }
        container(column![title, buttons].spacing(4. * s))
            .padding(iced::Padding {
                top: 6. * s,
                right: 5. * s,
                bottom: 0.,
                left: 5. * s,
            })
            .width(Fill)
            .height(Length::Fixed(header_height))
            .align_y(Alignment::Start)
            .into()
    }
}

pub(crate) struct TrackHeaderParts<'a> {
    track: &'a kerframe_core::Track,
    color_marker: Element<'a, Message>,
    id_button: Element<'a, Message>,
    input: Element<'a, Message>,
    fx: Element<'a, Message>,
    lock: Element<'a, Message>,
    audio_buttons: Vec<Element<'a, Message>>,
    gain: Option<Element<'a, Message>>,
    compact: bool,
    header_height: f32,
    s: f32,
}
