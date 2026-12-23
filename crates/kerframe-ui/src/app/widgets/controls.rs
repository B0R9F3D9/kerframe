//! Shared compact buttons, segmented controls and tooltips.

use std::time::Duration;

use iced::widget::{button, container, text};
use iced::{Alignment, Element, Fill, Length};

use crate::app::App;
use crate::app::Message;
use crate::fonts;
use crate::style;
use crate::style::button_ghost;
use crate::style::button_primary;

pub(crate) const FOOTER_HEIGHT: f32 = style::COMPACT_HEIGHT + 8.0;

impl App {
    pub(crate) fn compact_button<'a>(
        &'a self,
        label: &'a str,
        active: bool,
        msg: Message,
    ) -> Element<'a, Message> {
        let s = self.tokens.ui_scale;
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
                style::selected(&self.tokens, status)
            } else {
                button_ghost(&self.tokens, status)
            }
        })
        .into()
    }

    pub(crate) fn icon_tooltip<'a>(
        &'a self,
        content: impl Into<Element<'a, Message>>,
        label: impl Into<String>,
    ) -> Element<'a, Message> {
        let scale = self.tokens.ui_scale;
        let tokens = self.tokens.clone();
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

    pub(crate) fn segment_button<'a>(
        &'a self,
        label: &'a str,
        active: bool,
        msg: Message,
    ) -> Element<'a, Message> {
        self.segment_button_enabled(label, active, true, msg, "")
    }

    pub(crate) fn segment_button_enabled<'a>(
        &'a self,
        label: &'a str,
        active: bool,
        enabled: bool,
        msg: Message,
        tip: impl Into<String>,
    ) -> Element<'a, Message> {
        let s = self.tokens.ui_scale;
        let tokens = self.tokens.clone();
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
            style::button_segment(&tokens, active, status)
        });
        let tip = tip.into();
        if tip.is_empty() {
            control.into()
        } else {
            self.icon_tooltip(control, tip)
        }
    }

    pub(crate) fn bypass_fx_button<'a>(
        &'a self,
        active: bool,
        enabled: bool,
    ) -> Element<'a, Message> {
        let s = self.tokens.ui_scale;
        let tokens = self.tokens.clone();
        let label = if active { "Bypass FX" } else { "FX" };
        let control = button(style::button_label(
            label,
            style::FONT_CONTROL * s,
            None,
            false,
        ))
        .height(Length::Fixed(style::COMPACT_HEIGHT * s))
        .padding([0., 7. * s])
        .on_press_maybe(enabled.then_some(Message::ToggleBypassAllFx))
        .style(move |_, status| {
            let status = if enabled {
                status
            } else {
                button::Status::Disabled
            };
            style::button_warning_toggle(&tokens, active, status)
        });
        self.icon_tooltip(
            control,
            if active {
                "Bypass All FX: on (preview only)"
            } else {
                "Bypass All FX: off (preview only)"
            },
        )
    }
    pub(crate) fn control_button<'a>(
        &'a self,
        label: &'a str,
        active: bool,
        enabled: bool,
        msg: Message,
    ) -> Element<'a, Message> {
        let s = self.tokens.ui_scale;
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
                button_primary(&self.tokens, status)
            } else if modal {
                style::button_secondary(&self.tokens, status)
            } else if active {
                style::button_segment(&self.tokens, true, status)
            } else {
                button_ghost(&self.tokens, status)
            }
        })
        .into()
    }

    pub(crate) fn segment<'a>(&'a self, items: Element<'a, Message>) -> Element<'a, Message> {
        container(items)
            .padding(2. * self.tokens.ui_scale)
            .style(|_| container::Style {
                background: Some(self.tokens.ui.bg_base.to_iced().into()),
                ..style::card_surface(&self.tokens)
            })
            .into()
    }

    pub(crate) fn owned_compact_button<'a>(
        &'a self,
        label: String,
        active: bool,
        msg: Message,
    ) -> Element<'a, Message> {
        let s = self.tokens.ui_scale;
        button(
            container(
                text(label)
                    .wrapping(text::Wrapping::None)
                    .size(style::FONT_CONTROL * s)
                    .color(self.tokens.ui.text_primary.to_iced()),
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
                style::selected(&self.tokens, status)
            } else {
                button_ghost(&self.tokens, status)
            }
        })
        .into()
    }
}
