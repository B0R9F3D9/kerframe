mod ring;
use crate::app::model::toast::{Toast, ToastKind, ToastLifetime};
use crate::app::{App, Message, editor_layout_metrics};
use crate::style;
use ToastPosition::*;
use iced::{
    Alignment, Element, Fill, Length, Padding,
    alignment::{Horizontal, Vertical},
    widget::{Space, button, container, mouse_area, opaque, row, shader, stack, text},
};
use kerframe_core::ToastPosition;
const CLOSE_SIZE: f32 = 24.;
impl App {
    fn toast_card<'a>(&'a self, t: &'a Toast, available: f32) -> Element<'a, Message> {
        let s = self.tokens.ui_scale;
        let ui = &self.tokens.ui;
        let color = match t.kind {
            ToastKind::Error => ui.danger,
            ToastKind::Warning => ui.warning,
            ToastKind::Success => ui.success,
            ToastKind::Info => ui.accent,
        }
        .to_iced();
        let close = self.toast_close_button(t, color, s);
        let max = (self.viewport_size.width * 0.36)
            .clamp(280. * s, 460. * s)
            .min(available);
        let gap = 8. * s;
        let padding = 10. * s;
        let stripe = 3. * s;
        let action_width = 58. * s;
        let badge_width = t.repeats.as_ref().map_or(0., |label| {
            (label.chars().count() as f32 * style::FONT_HUD * 0.65 + 8.) * s
        });
        let reserved = Self::toast_reserved(t, s);
        let mut lines = iced::widget::column![
            text(t.message.as_str())
                .size(style::FONT_CONTROL * s)
                .color(ui.text_primary.to_iced())
                .wrapping(text::Wrapping::WordOrGlyph)
        ]
        .spacing(2. * s);
        if let Some(detail) = &t.detail {
            lines = lines.push(
                text(detail.as_str())
                    .size(style::FONT_HUD * s)
                    .color(ui.text_secondary.to_iced())
                    .wrapping(text::Wrapping::WordOrGlyph),
            );
        }
        // The width constraint must not participate in spacing between text lines.
        let message = container(iced::widget::column![
            Space::new().width((240. * s - reserved).max(0.)),
            lines
        ])
        .max_width((max - reserved).max(0.));
        let mut body = row![Space::new().width(stripe), message]
            .spacing(gap)
            .align_y(Alignment::Center);
        if let Some(repeats) = &t.repeats {
            body = body.push(
                container(
                    text(repeats.as_str())
                        .size(style::FONT_HUD * s)
                        .color(color),
                )
                .center_x(badge_width)
                .style(|_| container::Style {
                    background: Some(ui.bg_hover.to_iced().into()),
                    border: iced::border::rounded(self.tokens.metrics.radius_sm),
                    ..Default::default()
                }),
            );
        }
        if let Some(action) = &t.action {
            body = body.push(
                button(
                    container(
                        text(if t.copied { "Copied" } else { action.label() })
                            .size(style::FONT_CONTROL * s)
                            .color(ui.accent.to_iced()),
                    )
                    .center_x(Fill),
                )
                .on_press(Message::ToastAction(t.id))
                .width(action_width)
                .padding([2. * s, 4. * s])
                .style(|_, status| style::button_ghost(&self.tokens, status)),
            );
        }
        let body = body.push(close);
        let accent = container(Space::new())
            .width(stripe)
            .height(Fill)
            .style(move |_| container::Style {
                background: Some(color.into()),
                border: iced::border::rounded(stripe * 0.5),
                ..Default::default()
            });
        let card = container(stack![body, accent])
            .padding([8. * s, padding])
            .width(Length::Shrink)
            .max_width(max)
            .style(|_| container::Style {
                background: Some(ui.context_menu_bg.to_iced().into()),
                ..style::modal_card(&self.tokens)
            });
        opaque(
            mouse_area(card)
                .on_enter(Message::ToastHover(t.id, true))
                .on_exit(Message::ToastHover(t.id, false)),
        )
    }
    fn toast_close_button<'a>(
        &'a self,
        t: &'a Toast,
        color: iced::Color,
        s: f32,
    ) -> Element<'a, Message> {
        let ui = &self.tokens.ui;
        let size = CLOSE_SIZE * s;
        let mut close = stack![].width(size).height(size);
        if matches!(t.lifetime, ToastLifetime::Timed { .. }) {
            close = close.push(
                shader(ring::Ring {
                    id: t.id,
                    lifetime: t.lifetime,
                    color: if self.toast_hover_owner.is_some() {
                        color.scale_alpha(0.65)
                    } else {
                        color
                    },
                    track: ui.text_secondary.to_iced().scale_alpha(0.22),
                })
                .width(size)
                .height(size),
            );
        }
        let close = close.push(
            container(
                text("×")
                    .line_height(text::LineHeight::Relative(1.))
                    .size(15. * s)
                    .color(ui.text_primary.to_iced()),
            )
            .center(size),
        );
        button(close)
            .padding(0)
            .width(size)
            .height(size)
            .on_press(Message::DismissToast(t.id))
            .style(move |_, status| {
                let mut style = style::button_ghost(&self.tokens, status);
                style.border.radius = (size * 0.5).into();
                style
            })
            .into()
    }

    fn toast_reserved(t: &Toast, s: f32) -> f32 {
        let gap = 8. * s;
        let padding = 10. * s;
        let stripe = 3. * s;
        let action_width = 58. * s;
        let badge_width = t.repeats.as_ref().map_or(0., |label| {
            (label.chars().count() as f32 * style::FONT_HUD * 0.65 + 8.) * s
        });
        padding * 2.
            + if t.repeats.is_some() {
                badge_width + gap
            } else {
                0.
            }
            + stripe
            + gap * 2.
            + CLOSE_SIZE * s
            + if t.action.is_some() {
                action_width + gap
            } else {
                0.
            }
    }

    pub(in crate::app) fn toast<'a>(&'a self, base: Element<'a, Message>) -> Element<'a, Message> {
        let Some(t) = self.notice.as_ref() else {
            return base;
        };
        if self.toast_hidden() {
            return base;
        }
        let s = self.tokens.ui_scale;

        let pos = self.settings.appearance.toast_position;
        let x = match pos {
            TopLeft | BottomLeft => Horizontal::Left,
            TopCenter | BottomCenter => Horizontal::Center,
            _ => Horizontal::Right,
        };
        let y = match pos {
            TopLeft | TopRight | TopCenter => Vertical::Top,
            _ => Vertical::Bottom,
        };
        let meter = if pos == BottomRight && !self.layout.timeline_collapsed {
            editor_layout_metrics(self.viewport_size, s, self.tokens.metrics.panel_gap).meter_width
        } else {
            0.
        };
        let available = (self.viewport_size.width - 28. * s - meter).max(0.);
        let toast = self.toast_card(t, available);
        let layer = container(toast)
            .width(Fill)
            .height(Fill)
            .align_x(x)
            .align_y(y)
            .padding(
                Padding::from(14. * s)
                    .top(46. * s)
                    .bottom(36. * s)
                    .right(meter + 14. * s),
            );
        stack![base, layer].width(Fill).height(Fill).into()
    }
}

#[cfg(test)]
mod tests;
