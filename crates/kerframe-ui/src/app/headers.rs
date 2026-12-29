use crate::app::App;
use crate::app::Message;
use iced::widget::{button, canvas, container, row, space, text};
use iced::widget::{column, text_input};
use iced::{Alignment, Element, Fill, Length, Theme};
use iced::{Point, Rectangle, Size, mouse};
use kerframe_core::TrackId;
use kerframe_core::{PropertyChange as P, TrackColor as C, TrackKind, TrackKind as K};
use kerframe_design::fonts;
use kerframe_design::style;
use kerframe_design::style::button_ghost;
use kerframe_design::style::panel_container;
use kerframe_design::theme::HexColor;
use kerframe_design::theme::ThemeTokens;
pub(super) use kerframe_design::widgets::controls::FOOTER_HEIGHT;
use kerframe_design::widgets::menu;
use kerframe_session::playback::preview_control::ActiveInteractiveEdit;
use kerframe_session::playback::preview_control::InteractiveEditKind;
use kerframe_session::playback::preview_control::PreviewController;
use std::sync::Arc;

pub(super) const HEADERS_WIDTH: f32 = 206.0;
const GAIN_SLIDER_WIDTH: f32 = 112.0;
const GAIN_SLIDER_HEIGHT: f32 = 18.0;

pub(super) fn track_name_input_id(track_id: &TrackId) -> iced::widget::Id {
    iced::widget::Id::from(format!("track-name:{}", track_id.as_str()))
}

fn gain_db_label(value: f32) -> String {
    if value <= -95.5 {
        "-96 dB".to_owned()
    } else if value.round() == 0.0 {
        "0 dB".to_owned()
    } else {
        format!("{value:+.0} dB")
    }
}

struct RenameFocusArea<'a> {
    content: Element<'a, Message>,
    target_id: iced::widget::Id,
    on_focus: Message,
    on_blur: Message,
}

struct FocusProbe<'a> {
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

fn tracked_rename_input<'a>(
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

struct GainSliderProgram {
    track_id: TrackId,
    value: f32,
    tokens: ThemeTokens,
    controller: Arc<PreviewController>,
    identity: u64,
    revision: u64,
    on_preview: Arc<dyn Fn(&TrackId, f32) + Send + Sync>,
    on_cancel: Arc<dyn Fn(&TrackId) + Send + Sync>,
}

#[derive(Default)]
struct GainSliderState {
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

struct HeightHandleProgram {
    track_id: TrackId,
    height: f32,
    tokens: ThemeTokens,
}

#[derive(Default)]
struct HeightHandleState {
    drag: Option<(f32, f32)>,
    preview: Option<f32>,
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
    pub(super) fn headers_width(&self) -> f32 {
        HEADERS_WIDTH * self.tokens.ui_scale
    }

    pub(super) fn headers_footer(&self) -> Element<'_, Message> {
        let s = self.tokens.ui_scale;
        container(
            row![
                self.compact_button("+ Video", false, Message::AddTrack(TrackKind::Video)),
                self.compact_button("+ Audio", false, Message::AddTrack(TrackKind::Audio)),
                self.compact_button("+ Text", false, Message::AddTrack(TrackKind::OverlayText)),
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

    pub(super) fn headers(&self) -> Element<'_, Message> {
        let viewport = self
            .with_track_heights(&self.timeline_view.viewport(1.0))
            .without_ruler();
        let layout = crate::timeline::TrackLayout::new(&viewport, self.tokens.ui_scale);
        let s = layout.scale;
        let mut rows = column![];
        let palette = [
            (C::Blue, self.tokens.nle.track_color_blue),
            (C::Teal, self.tokens.nle.track_color_teal),
            (C::Green, self.tokens.nle.track_color_green),
            (C::Yellow, self.tokens.nle.track_color_yellow),
            (C::Orange, self.tokens.nle.track_color_orange),
            (C::Purple, self.tokens.nle.track_color_purple),
            (C::Red, self.tokens.nle.track_color_red),
            (C::Gray, self.tokens.nle.track_color_gray),
        ];
        let project = self.snapshot.project();
        for track_index in crate::timeline::display_order(project) {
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
        layout: &crate::timeline::TrackLayout,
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
        let lock = self.compact_button(
            "L",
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
        menu::right_click_area(layout.track_top(track_index), row_content, move |point| {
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
                compact_row = compact_row.push(self.compact_button(
                    "H",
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
            buttons = buttons.push(self.compact_button(
                "H",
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

struct TrackHeaderParts<'a> {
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

#[cfg(test)]
mod tests {
    use super::*;
    use kerframe_core::{CanvasSettings, Project, ProjectSnapshot};
    use kerframe_design::theme::{DEFAULT_THEME_ID, ThemeOverrides, ThemeRegistry};
    use kerframe_render::PreviewScale;
    use kerframe_session::playback::transport::Transport;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Mutex, PoisonError};

    fn update_height(
        program: &HeightHandleProgram,
        state: &mut HeightHandleState,
        event: &canvas::Event,
        bounds: Rectangle,
        point: Option<(f32, f32)>,
    ) -> Option<Option<Message>> {
        let cursor = point.map_or(mouse::Cursor::Unavailable, |(x, y)| {
            mouse::Cursor::Available(Point::new(x, y))
        });
        <HeightHandleProgram as canvas::Program<Message>>::update(
            program, state, event, bounds, cursor,
        )
        .map(|action| action.into_inner().0)
    }

    fn update_gain(
        program: &GainSliderProgram,
        state: &mut GainSliderState,
        event: &canvas::Event,
        bounds: Rectangle,
        x: f32,
        y: f32,
    ) -> Option<(Option<Message>, iced::event::Status)> {
        let cursor = mouse::Cursor::Available(Point::new(x, y));
        let action = <GainSliderProgram as canvas::Program<Message>>::update(
            program, state, event, bounds, cursor,
        )?;
        let (message, _, status) = action.into_inner();
        Some((message, status))
    }

    fn height_fixture() -> (
        Rectangle,
        canvas::Event,
        HeightHandleProgram,
        HeightHandleProgram,
    ) {
        let tokens = ThemeRegistry::builtin()
            .resolve(DEFAULT_THEME_ID, &ThemeOverrides::default())
            .expect("theme");
        let bounds = Rectangle {
            x: 0.0,
            y: 100.0,
            width: 200.0,
            height: 4.0,
        };
        let press = canvas::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left));
        let program_a = HeightHandleProgram {
            track_id: TrackId::from("t1"),
            height: 56.0,
            tokens: tokens.clone(),
        };
        let program_b = HeightHandleProgram {
            track_id: TrackId::from("t2"),
            height: 56.0,
            tokens,
        };
        (bounds, press, program_a, program_b)
    }

    #[test]
    fn height_handle_ignores_outside_press_and_drags_independently() {
        let (bounds, press, program_a, program_b) = height_fixture();
        let mut state_a = HeightHandleState::default();
        let mut state_b = HeightHandleState::default();
        assert!(
            update_height(
                &program_a,
                &mut state_a,
                &press,
                bounds,
                Some((20.0, 130.0))
            )
            .is_none()
        );
        assert!(state_a.drag.is_none());
        for (program, state) in [(&program_a, &mut state_a), (&program_b, &mut state_b)] {
            let message =
                update_height(program, state, &press, bounds, Some((20.0, 102.0))).expect("press");
            assert!(message.is_none());
        }
        let motion_a = canvas::Event::Mouse(mouse::Event::CursorMoved {
            position: Point::new(20.0, 122.0),
        });
        let message = update_height(
            &program_a,
            &mut state_a,
            &motion_a,
            bounds,
            Some((20.0, 122.0)),
        )
        .expect("motion a");
        assert!(message.is_none());
        assert_eq!(state_a.preview, Some(76.0));
        assert_eq!(state_b.preview, Some(56.0));
        let motion_b = canvas::Event::Mouse(mouse::Event::CursorMoved {
            position: Point::new(20.0, 152.0),
        });
        let message = update_height(
            &program_b,
            &mut state_b,
            &motion_b,
            bounds,
            Some((20.0, 152.0)),
        )
        .expect("motion b");
        assert!(message.is_none());
        assert_eq!(state_b.preview, Some(106.0));
    }

    #[test]
    fn height_handle_release_commits_preview_or_clamps_available_cursor() {
        let (bounds, press, program_a, program_b) = height_fixture();
        let motion_a = canvas::Event::Mouse(mouse::Event::CursorMoved {
            position: Point::new(20.0, 122.0),
        });
        let motion_b = canvas::Event::Mouse(mouse::Event::CursorMoved {
            position: Point::new(20.0, 152.0),
        });
        let release = canvas::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left));
        let mut state_a = HeightHandleState::default();
        let mut state_b = HeightHandleState::default();
        for (program, state) in [(&program_a, &mut state_a), (&program_b, &mut state_b)] {
            let _ = update_height(program, state, &press, bounds, Some((20.0, 102.0)));
        }
        let _ = update_height(
            &program_a,
            &mut state_a,
            &motion_a,
            bounds,
            Some((20.0, 122.0)),
        );
        let _ = update_height(
            &program_b,
            &mut state_b,
            &motion_b,
            bounds,
            Some((20.0, 152.0)),
        );
        let message =
            update_height(&program_a, &mut state_a, &release, bounds, None).expect("release a");
        let Some(Message::SetTrackHeight { track_id, height }) = message else {
            panic!("expected SetTrackHeight for track a");
        };
        assert_eq!(track_id, TrackId::from("t1"));
        assert_eq!(height, 76.0);
        assert!(state_a.drag.is_none());
        assert!(state_a.preview.is_none());
        let message =
            update_height(&program_b, &mut state_b, &release, bounds, None).expect("release b");
        let Some(Message::SetTrackHeight { track_id, height }) = message else {
            panic!("expected SetTrackHeight for track b");
        };
        assert_eq!(track_id, TrackId::from("t2"));
        assert_eq!(height, 106.0);
        let mut state_c = HeightHandleState::default();
        let _ = update_height(
            &program_a,
            &mut state_c,
            &press,
            bounds,
            Some((20.0, 102.0)),
        );
        let _ = update_height(
            &program_a,
            &mut state_c,
            &motion_a,
            bounds,
            Some((20.0, 122.0)),
        );
        let message = update_height(
            &program_a,
            &mut state_c,
            &release,
            bounds,
            Some((20.0, 900.0)),
        )
        .expect("release outside with cursor");
        let Some(Message::SetTrackHeight { height, .. }) = message else {
            panic!("expected clamped SetTrackHeight");
        };
        assert_eq!(height, 180.0);
    }

    #[test]
    fn track_height_handle_drags_locally_and_commits_once_on_release() {
        let tokens = ThemeRegistry::builtin()
            .resolve(DEFAULT_THEME_ID, &ThemeOverrides::default())
            .expect("theme");
        let program = HeightHandleProgram {
            track_id: TrackId::from("t1"),
            height: 56.0,
            tokens,
        };
        let mut state = HeightHandleState::default();
        let bounds = Rectangle {
            x: 0.0,
            y: 100.0,
            width: 200.0,
            height: 4.0,
        };
        let press = canvas::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left));
        let action = <HeightHandleProgram as canvas::Program<Message>>::update(
            &program,
            &mut state,
            &press,
            bounds,
            mouse::Cursor::Available(Point::new(20.0, 102.0)),
        )
        .expect("press captured");
        let (message, _, _) = action.into_inner();
        assert!(message.is_none());
        let move_event = canvas::Event::Mouse(mouse::Event::CursorMoved {
            position: Point::new(20.0, 132.0),
        });
        let action = <HeightHandleProgram as canvas::Program<Message>>::update(
            &program,
            &mut state,
            &move_event,
            bounds,
            mouse::Cursor::Available(Point::new(20.0, 132.0)),
        )
        .expect("move captured");
        let (message, _, _) = action.into_inner();
        assert!(message.is_none(), "drag motion must stay local");
        assert_eq!(state.preview, Some(86.0));
        let release = canvas::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left));
        let action = <HeightHandleProgram as canvas::Program<Message>>::update(
            &program,
            &mut state,
            &release,
            bounds,
            mouse::Cursor::Available(Point::new(20.0, 132.0)),
        )
        .expect("release captured");
        let (message, _, _) = action.into_inner();
        let Some(Message::SetTrackHeight { track_id, height }) = message else {
            panic!("expected SetTrackHeight, got {message:?}");
        };
        assert_eq!(track_id, TrackId::from("t1"));
        assert!((height - 86.0).abs() < 0.01);
        assert!(state.drag.is_none());
        assert!(state.preview.is_none());
    }

    #[test]
    fn gain_label_rounds_signed_zero_to_zero_db() {
        assert_eq!(gain_db_label(-0.4), "0 dB");
        assert_eq!(gain_db_label(0.4), "0 dB");
        assert_eq!(gain_db_label(-0.0), "0 dB");
        assert_eq!(gain_db_label(-95.5), "-96 dB");
        assert_eq!(gain_db_label(-3.6), "-4 dB");
        assert_eq!(gain_db_label(3.4), "+3 dB");
    }

    struct GainFixture {
        program: GainSliderProgram,
        bounds: Rectangle,
        previews: Arc<Mutex<Vec<f32>>>,
        cancelled: Arc<AtomicBool>,
    }

    fn gain_fixture() -> GainFixture {
        let tokens = ThemeRegistry::builtin()
            .resolve(DEFAULT_THEME_ID, &ThemeOverrides::default())
            .expect("theme");
        let previews = Arc::new(Mutex::new(Vec::new()));
        let previews_for_cb = Arc::clone(&previews);
        let cancelled = Arc::new(AtomicBool::new(false));
        let cancelled_for_cb = Arc::clone(&cancelled);
        let snapshot = Arc::new(ProjectSnapshot::new(
            0,
            Project::new(CanvasSettings::default()),
        ));
        let transport = Arc::new(Transport::new(None, None, 1_000_000));
        let controller =
            PreviewController::new(Arc::clone(&snapshot), PreviewScale::Full, transport);
        let program = GainSliderProgram {
            track_id: TrackId::from("audio"),
            value: 0.0,
            tokens,
            controller,
            identity: snapshot.identity(),
            revision: snapshot.revision(),
            on_preview: Arc::new(move |_, gain_db| {
                previews_for_cb
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(gain_db);
            }),
            on_cancel: Arc::new(move |_| {
                cancelled_for_cb.store(true, Ordering::Release);
            }),
        };
        GainFixture {
            program,
            bounds: Rectangle {
                x: 10.0,
                y: 10.0,
                width: GAIN_SLIDER_WIDTH,
                height: GAIN_SLIDER_HEIGHT,
            },
            previews,
            cancelled,
        }
    }

    fn gain_press() -> canvas::Event {
        canvas::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left))
    }

    fn gain_move(x: f32, bounds: Rectangle) -> canvas::Event {
        canvas::Event::Mouse(mouse::Event::CursorMoved {
            position: Point::new(x, bounds.y + 9.0),
        })
    }

    fn gain_redraw() -> canvas::Event {
        canvas::Event::Window(iced::window::Event::RedrawRequested(
            crate::app::tests::test_redraw_instant(),
        ))
    }

    fn gain_release() -> canvas::Event {
        canvas::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left))
    }

    #[test]
    fn gain_slider_drag_previews_once_and_commits_on_release() {
        let fixture = gain_fixture();
        let program = fixture.program;
        let bounds = fixture.bounds;
        let y = bounds.y + 9.0;
        let mut state = GainSliderState::default();
        let (message, status) = update_gain(
            &program,
            &mut state,
            &gain_press(),
            bounds,
            bounds.x + 45.2,
            y,
        )
        .expect("press");
        assert_eq!(message, None);
        assert_eq!(status, iced::event::Status::Captured);
        assert_eq!(
            program.controller.active_edit().map(|edit| edit.kind),
            Some(InteractiveEditKind::TrackGainDrag),
            "gain drag must register an interactive edit to block shortcuts/MCP"
        );
        let (message, status) = update_gain(
            &program,
            &mut state,
            &gain_move(bounds.x + 50.6, bounds),
            bounds,
            bounds.x + 50.6,
            y,
        )
        .expect("move");
        assert_eq!(message, None, "slider motion must not publish App messages");
        assert_eq!(status, iced::event::Status::Captured);
        assert!(
            fixture
                .previews
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .is_empty(),
            "preview updates are coalesced until the redraw pass"
        );
        let action = update_gain(
            &program,
            &mut state,
            &gain_redraw(),
            bounds,
            bounds.x + 50.6,
            y,
        );
        assert!(action.is_none());
        let previews = fixture
            .previews
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        assert_eq!(previews.len(), 1);
        assert!((previews[0] - 12.0).abs() < 0.2, "{previews:?}");
        let (message, status) = update_gain(
            &program,
            &mut state,
            &gain_release(),
            bounds,
            bounds.x + 50.6,
            y,
        )
        .expect("release");
        let Some(Message::CommitTrackGain { track_id, gain_db }) = message else {
            panic!("expected CommitTrackGain, got {message:?}");
        };
        assert_eq!(track_id, TrackId::from("audio"));
        assert!((gain_db - 12.0).abs() < 0.2);
        assert_eq!(status, iced::event::Status::Captured);
        assert!(program.controller.active_edit().is_none());
        assert!(!fixture.cancelled.load(Ordering::Acquire));
    }

    #[test]
    fn gain_slider_return_to_origin_cancels_preview_without_commit() {
        let fixture = gain_fixture();
        let program = fixture.program;
        let bounds = fixture.bounds;
        let y = bounds.y + 9.0;
        let mut state = GainSliderState::default();
        assert!(
            update_gain(
                &program,
                &mut state,
                &gain_press(),
                bounds,
                bounds.x + 45.2,
                y
            )
            .is_some()
        );
        let _ = update_gain(
            &program,
            &mut state,
            &gain_move(bounds.x + 50.6, bounds),
            bounds,
            bounds.x + 50.6,
            y,
        );
        let _ = update_gain(
            &program,
            &mut state,
            &gain_redraw(),
            bounds,
            bounds.x + 50.6,
            y,
        );
        let _ = update_gain(
            &program,
            &mut state,
            &gain_move(bounds.x + 45.2, bounds),
            bounds,
            bounds.x + 45.2,
            y,
        );
        let _ = update_gain(
            &program,
            &mut state,
            &gain_redraw(),
            bounds,
            bounds.x + 45.2,
            y,
        );
        let (message, _) = update_gain(
            &program,
            &mut state,
            &gain_release(),
            bounds,
            bounds.x + 45.2,
            y,
        )
        .expect("release at origin");
        assert!(message.is_none());
        assert!(fixture.cancelled.load(Ordering::Acquire));
        assert!(program.controller.active_edit().is_none());
    }
}
