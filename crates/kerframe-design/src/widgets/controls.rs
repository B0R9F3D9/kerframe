//! Shared compact buttons, segmented controls and tooltips.

use std::time::Duration;

use iced::widget::{button, container, text};
use iced::{Alignment, Element, Fill, Length};

use crate::fonts;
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
    .style(move |_, status| {
        if active {
            style::selected(tokens, status)
        } else {
            button_ghost(tokens, status)
        }
    })
    .into()
}

#[must_use]
pub fn icon_tooltip<'a, M: Clone + 'a>(
    tokens: &ThemeTokens,
    content: impl Into<Element<'a, M>>,
    label: impl Into<String>,
) -> Element<'a, M> {
    let scale = tokens.ui_scale;
    let tokens = tokens.clone();
    let label = label.into();
    let tip = container(
        text(label)
            .size(style::FONT_HUD * scale)
            .font(fonts::GEIST_MONO)
            .color(tokens.ui.text_primary.to_iced()),
    )
    .padding([3.0 * scale, 6.0 * scale])
    .style(move |_| style::tooltip_box(&tokens));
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
        None,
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

#[must_use]
pub fn bypass_fx_button<'a, M: Clone + 'a>(
    tokens: &'a ThemeTokens,
    active: bool,
    enabled: bool,
    toggle_msg: M,
) -> Element<'a, M> {
    let s = tokens.ui_scale;
    let label = if active { "Bypass FX" } else { "FX" };
    let control = button(style::button_label(
        label,
        style::FONT_CONTROL * s,
        None,
        false,
    ))
    .height(Length::Fixed(style::COMPACT_HEIGHT * s))
    .padding([0., 7. * s])
    .on_press_maybe(enabled.then_some(toggle_msg))
    .style(move |_, status| {
        let status = if enabled {
            status
        } else {
            button::Status::Disabled
        };
        style::button_warning_toggle(tokens, active, status)
    });
    icon_tooltip(
        tokens,
        control,
        if active {
            "Bypass All FX: on (preview only)"
        } else {
            "Bypass All FX: off (preview only)"
        },
    )
}

#[must_use]
pub fn control_button<'a, M: Clone + 'a>(
    tokens: &'a ThemeTokens,
    label: &'a str,
    active: bool,
    enabled: bool,
    msg: M,
) -> Element<'a, M> {
    let s = tokens.ui_scale;
    let modal = matches!(
        label,
        "Cancel"
            | "Apply"
            | "Open…"
            | "New Project"
            | "Save"
            | "Don't Save"
            | "Whole Timeline"
            | "Close"
    );
    button(style::button_label(
        label,
        style::FONT_CONTROL * s,
        None,
        false,
    ))
    .height(Length::Fixed(
        if modal {
            style::MODAL_HEIGHT
        } else {
            style::CONTROL_HEIGHT
        } * s,
    ))
    .padding([0., 10. * s])
    .on_press_maybe(enabled.then_some(msg))
    .style(move |_, status| {
        if active && matches!(label, "New Project" | "Save" | "Apply" | "Export") {
            button_primary(tokens, status)
        } else if modal {
            style::button_secondary(tokens, status)
        } else if active {
            style::button_segment(tokens, true, status)
        } else {
            button_ghost(tokens, status)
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
    .style(move |_, status| {
        if active {
            style::selected(tokens, status)
        } else {
            button_ghost(tokens, status)
        }
    })
    .into()
}
