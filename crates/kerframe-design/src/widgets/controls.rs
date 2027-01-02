//! Shared compact buttons, segmented controls and tooltips.

use iced::widget::{row, space};
use std::time::Duration;

use iced::widget::{button, container, text};
use iced::{Alignment, Element, Fill, Length};

use crate::fonts;
use crate::icons::Icon;
use crate::style;
use crate::style::button_ghost;
use crate::style::button_primary;
use crate::theme::ThemeTokens;

pub const FOOTER_HEIGHT: f32 = style::COMPACT_HEIGHT + 8.0;

#[must_use]
pub fn compact_button<'a, M: Clone + 'a>(
    tokens: &'a ThemeTokens,
    label: &'a str,
    active: bool,
    msg: M,
) -> Element<'a, M> {
    let s = tokens.ui_scale;
    button(style::button_label(
        label,
        style::FONT_CONTROL * s,
        None,
        false,
    ))
    .height(Length::Fixed(style::COMPACT_HEIGHT * s))
    .padding([0., 5. * s])
    .on_press(msg)
    .style(toggle_button_style(tokens, active))
    .into()
}

#[must_use]
pub fn icon_tooltip<'a, M: Clone + 'a>(
    tokens: &'a ThemeTokens,
    content: impl Into<Element<'a, M>>,
    label: impl Into<String>,
) -> Element<'a, M> {
    let scale = tokens.ui_scale;
    let label = label.into();
    let tip = container(
        text(label)
            .size(style::FONT_HUD * scale)
            .font(fonts::GEIST_MONO)
            .color(tokens.ui.text_primary.to_iced()),
    )
    .padding([3.0 * scale, 6.0 * scale])
    .style(move |_| style::tooltip_box(tokens));
    iced::widget::tooltip(content, tip, iced::widget::tooltip::Position::Bottom)
        .delay(Duration::from_millis(400))
        .gap(4.0 * scale)
        .into()
}

#[must_use]
pub fn segment_button<'a, M: Clone + 'a>(
    tokens: &'a ThemeTokens,
    label: &'a str,
    active: bool,
    msg: M,
) -> Element<'a, M> {
    segment_button_enabled(tokens, label, active, true, msg, "")
}

#[must_use]
pub fn segment_button_enabled<'a, M: Clone + 'a>(
    tokens: &'a ThemeTokens,
    label: &'a str,
    active: bool,
    enabled: bool,
    msg: M,
    tip: impl Into<String>,
) -> Element<'a, M> {
    let s = tokens.ui_scale;
    let control = button(style::button_label(
        label,
        style::FONT_CONTROL * s,
        Some(fonts::GEIST),
        false,
    ))
    .height(Length::Fixed(style::COMPACT_HEIGHT * s))
    .padding([0., 6. * s])
    .on_press_maybe(enabled.then_some(msg))
    .style(move |_, status| {
        let status = if enabled {
            status
        } else {
            button::Status::Disabled
        };
        style::button_segment(tokens, active, status)
    });
    let tip = tip.into();
    if tip.is_empty() {
        control.into()
    } else {
        icon_tooltip(tokens, control, tip)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ButtonSize {
    Control,
    Modal,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ButtonVariant {
    Ghost,
    Secondary,
    Primary,
    Segment,
}

#[must_use]
pub fn control_button<'a, M: Clone + 'a>(
    tokens: &'a ThemeTokens,
    label: &'a str,
    variant: ButtonVariant,
    size: ButtonSize,
    enabled: bool,
    msg: M,
) -> Element<'a, M> {
    let s = tokens.ui_scale;
    let height = match size {
        ButtonSize::Control => style::CONTROL_HEIGHT,
        ButtonSize::Modal => style::MODAL_HEIGHT,
    };
    button(style::button_label(
        label,
        style::FONT_CONTROL * s,
        Some(fonts::GEIST),
        false,
    ))
    .height(Length::Fixed(height * s))
    .padding([0., 10. * s])
    .on_press_maybe(enabled.then_some(msg))
    .style(move |_, status| {
        let status = if enabled {
            status
        } else {
            button::Status::Disabled
        };
        match variant {
            ButtonVariant::Ghost => button_ghost(tokens, status),
            ButtonVariant::Secondary => style::button_secondary(tokens, status),
            ButtonVariant::Primary => button_primary(tokens, status),
            ButtonVariant::Segment => style::button_segment(tokens, true, status),
        }
    })
    .into()
}

#[must_use]
pub fn segment<'a, M: Clone + 'a>(
    tokens: &'a ThemeTokens,
    items: Element<'a, M>,
) -> Element<'a, M> {
    container(items)
        .padding(2. * tokens.ui_scale)
        .style(move |_| container::Style {
            background: Some(tokens.ui.bg_base.to_iced().into()),
            ..style::card_surface(tokens)
        })
        .into()
}

#[must_use]
pub fn owned_compact_button<'a, M: Clone + 'a>(
    tokens: &'a ThemeTokens,
    label: String,
    active: bool,
    msg: M,
) -> Element<'a, M> {
    let s = tokens.ui_scale;
    button(
        container(
            text(label)
                .wrapping(text::Wrapping::None)
                .size(style::FONT_CONTROL * s)
                .color(tokens.ui.text_primary.to_iced()),
        )
        .clip(true)
        .height(Fill)
        .align_y(Alignment::Center),
    )
    .height(Length::Fixed(style::COMPACT_HEIGHT * s))
    .padding([0.0, 5.0 * s])
    .on_press(msg)
    .style(toggle_button_style(tokens, active))
    .into()
}

#[must_use]
pub fn add_button<'a, M: Clone + 'a>(
    tokens: &'a ThemeTokens,
    label: &'a str,
    msg: M,
) -> Element<'a, M> {
    let s = tokens.ui_scale;
    let content = iced::widget::row![
        Icon::Plus.view(12. * s),
        text(label)
            .size(style::FONT_CONTROL * s)
            .wrapping(text::Wrapping::None)
    ]
    .spacing(2. * s)
    .height(style::COMPACT_HEIGHT * s)
    .align_y(Alignment::Center);

    button(content)
        .padding([0., 5. * s])
        .on_press(msg)
        .style(move |_, status| button_ghost(tokens, status))
        .into()
}

#[must_use]
pub fn compact_icon<'a, M: Clone + 'a>(
    tokens: &'a ThemeTokens,
    icon: Icon,
    active: bool,
    msg: M,
) -> Element<'a, M> {
    let side = style::COMPACT_HEIGHT * tokens.ui_scale;

    button(container(icon.view(14. * tokens.ui_scale)).center(side))
        .padding(0)
        .on_press(msg)
        .style(toggle_button_style(tokens, active))
        .into()
}

fn toggle_button_style(
    tokens: &ThemeTokens,
    active: bool,
) -> impl Fn(&iced::Theme, button::Status) -> button::Style + '_ {
    move |_, status| {
        if active {
            style::selected(tokens, status)
        } else {
            button_ghost(tokens, status)
        }
    }
}

pub fn clear_icon_button<'a, M: Clone + 'a>(tokens: &'a ThemeTokens, message: M) -> Element<'a, M> {
    let scale = tokens.ui_scale;
    button(container(Icon::X.view(14. * scale)).center(28. * scale))
        .padding(0)
        .on_press(message)
        .style(move |_, status| button_ghost(tokens, status))
        .into()
}

pub fn modal_sidebar_nav_item<'a, M: Clone + 'a>(
    t: &'a ThemeTokens,
    label: &'a str,
    active: bool,
    message: M,
    count: Option<usize>,
) -> Element<'a, M> {
    let s = t.ui_scale;
    let stripe = container(space())
        .height(16. * s)
        .width(2. * s)
        .style(move |_| container::Style {
            background: active.then(|| t.ui.accent.to_iced().into()),
            ..Default::default()
        });
    let mut content = row![
        stripe,
        text(label)
            .size(13. * s)
            .width(Fill)
            .wrapping(text::Wrapping::None)
    ];
    if let Some(count) = count {
        content = content.push(
            container(
                text(count)
                    .size(11. * s)
                    .color(t.ui.text_secondary.to_iced()),
            )
            .padding([0., 8. * s]),
        );
    }
    button(
        content
            .spacing(9. * s)
            .align_y(Alignment::Center)
            .height(Fill),
    )
    .padding(0)
    .height(32. * s)
    .width(Fill)
    .clip(true)
    .on_press(message)
    .style(move |_, status| {
        let mut item = button_ghost(t, status);
        if active {
            item.background = Some(t.ui.bg_hover.to_iced().into());
            item.text_color = t.ui.text_primary.to_iced();
        }
        item
    })
    .into()
}
