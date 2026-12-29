mod ring;
#[cfg(test)]
mod tests;

use iced::{
    Alignment, Color, Element, Fill, Length,
    widget::{Space, button, container, mouse_area, opaque, shader, stack, text},
};
use std::time::{Duration, Instant};

use crate::style;
use crate::theme::ThemeTokens;

pub const CLOSE_SIZE: f32 = 24.;

#[derive(Clone, Copy)]
pub enum ToastLifetime {
    Timed {
        duration: Duration,
        elapsed: Duration,
        resumed_at: Option<Instant>,
    },
    Persistent,
}

impl ToastLifetime {
    pub fn timed(now: Instant, duration: Duration) -> Self {
        Self::Timed {
            duration,
            elapsed: Duration::ZERO,
            resumed_at: Some(now),
        }
    }

    pub fn hover(&mut self, inside: bool, now: Instant) {
        if let Self::Timed {
            elapsed,
            resumed_at,
            ..
        } = self
        {
            if inside {
                if let Some(start) = resumed_at.take() {
                    *elapsed += now.saturating_duration_since(start);
                }
            } else {
                resumed_at.get_or_insert(now);
            }
        }
    }

    #[must_use]
    pub fn remaining(self, now: Instant) -> Option<Duration> {
        let Self::Timed {
            duration,
            elapsed,
            resumed_at,
        } = self
        else {
            return None;
        };
        let running =
            resumed_at.map_or(Duration::ZERO, |start| now.saturating_duration_since(start));
        Some(duration.saturating_sub(elapsed.saturating_add(running)))
    }

    #[must_use]
    pub fn progress(self, now: Instant) -> Option<f32> {
        let Self::Timed { duration, .. } = self else {
            return None;
        };
        if duration.is_zero() {
            return Some(0.);
        }
        Some((self.remaining(now)?.as_secs_f32() / duration.as_secs_f32()).clamp(0., 1.))
    }
}

#[derive(Clone, Copy)]
pub enum ToastTone {
    Info,
    Success,
    Warning,
    Error,
}

impl ToastTone {
    #[must_use]
    pub fn color(self, tokens: &ThemeTokens) -> Color {
        match self {
            Self::Error => tokens.ui.danger.to_iced(),
            Self::Warning => tokens.ui.warning.to_iced(),
            Self::Success => tokens.ui.success.to_iced(),
            Self::Info => tokens.ui.accent.to_iced(),
        }
    }
}

#[derive(Clone, Copy)]
pub struct ToastContent<'a> {
    pub id: u64,
    pub message: &'a str,
    pub detail: Option<&'a str>,
    pub tone: ToastTone,
    pub repeats: Option<&'a str>,
    pub action_label: Option<&'a str>,
    pub lifetime: ToastLifetime,
    pub hovered: bool,
}

#[must_use]
pub fn toast_card<'a, M: Clone + 'a>(
    tokens: &'a ThemeTokens,
    content: ToastContent<'a>,
    max_width: f32,
    on_action: M,
    on_enter: M,
    on_exit: M,
    on_dismiss: M,
) -> Element<'a, M> {
    let s = tokens.ui_scale;
    let ui = &tokens.ui;
    let color = content.tone.color(tokens);
    let close = toast_close_button(tokens, content, color, on_dismiss);
    let gap = 8. * s;
    let padding = 10. * s;
    let stripe = 3. * s;
    let action_width = 58. * s;
    let badge_width = content.repeats.map_or(0., |label| {
        (label.chars().count() as f32 * style::FONT_HUD * 0.65 + 8.) * s
    });
    let reserved = toast_reserved(content, s);
    let mut lines = iced::widget::column![
        text(content.message)
            .size(style::FONT_CONTROL * s)
            .color(ui.text_primary.to_iced())
            .wrapping(text::Wrapping::WordOrGlyph)
    ]
    .spacing(2. * s);
    if let Some(detail) = content.detail {
        lines = lines.push(
            text(detail)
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
    .max_width((max_width - reserved).max(0.));
    let mut body = iced::widget::row![Space::new().width(stripe), message]
        .spacing(gap)
        .align_y(Alignment::Center);
    if let Some(repeats) = content.repeats {
        body = body.push(
            container(text(repeats).size(style::FONT_HUD * s).color(color))
                .center_x(badge_width)
                .style(move |_| container::Style {
                    background: Some(ui.bg_hover.to_iced().into()),
                    border: iced::border::rounded(tokens.metrics.radius_sm),
                    ..Default::default()
                }),
        );
    }
    if let Some(label) = content.action_label {
        body = body.push(
            button(
                container(
                    text(label)
                        .size(style::FONT_CONTROL * s)
                        .color(ui.accent.to_iced()),
                )
                .center_x(Fill),
            )
            .on_press(on_action)
            .width(action_width)
            .padding([2. * s, 4. * s])
            .style(move |_, status| style::button_ghost(tokens, status)),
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
        .max_width(max_width)
        .style(move |_| container::Style {
            background: Some(ui.context_menu_bg.to_iced().into()),
            ..style::modal_card(tokens)
        });
    opaque(mouse_area(card).on_enter(on_enter).on_exit(on_exit))
}

fn toast_close_button<'a, M: Clone + 'a>(
    tokens: &'a ThemeTokens,
    content: ToastContent<'a>,
    color: Color,
    on_dismiss: M,
) -> Element<'a, M> {
    let ui = &tokens.ui;
    let s = tokens.ui_scale;
    let size = CLOSE_SIZE * s;
    let mut close = stack![].width(size).height(size);
    if matches!(content.lifetime, ToastLifetime::Timed { .. }) {
        close = close.push(
            shader(ring::Ring {
                id: content.id,
                lifetime: content.lifetime,
                color: if content.hovered {
                    color.scale_alpha(0.65)
                } else {
                    color
                },
                track: ui.text_secondary.to_iced().scale_alpha(0.22),
                on_dismiss: on_dismiss.clone(),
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
        .on_press(on_dismiss)
        .style(move |_, status| {
            let mut style = style::button_ghost(tokens, status);
            style.border.radius = (size * 0.5).into();
            style
        })
        .into()
}

fn toast_reserved(content: ToastContent<'_>, s: f32) -> f32 {
    let gap = 8. * s;
    let padding = 10. * s;
    let stripe = 3. * s;
    let action_width = 58. * s;
    let badge_width = content.repeats.map_or(0., |label| {
        (label.chars().count() as f32 * style::FONT_HUD * 0.65 + 8.) * s
    });
    padding * 2.
        + if content.repeats.is_some() {
            badge_width + gap
        } else {
            0.
        }
        + stripe
        + gap * 2.
        + CLOSE_SIZE * s
        + if content.action_label.is_some() {
            action_width + gap
        } else {
            0.
        }
}
