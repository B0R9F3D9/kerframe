//! Token-driven modal shell, sidebar, cards, rows, inputs, limits, inline errors and banners.

use iced::widget::{
    Column, Row, button, container, pick_list, scrollable, space, text, text_input,
};
use iced::{Alignment, Element, Font, Length};

use crate::fonts;
use crate::style;
use crate::theme::ThemeTokens;

use super::{LimitField, SettingsField, SettingsMessage, SettingsModalState, SettingsTab};

/// Logical sidebar width before `ui_scale` from `DESIGN_SYSTEM.md` 4.
pub const SIDEBAR_WIDTH: f32 = 196.0;

fn panel_rule<'a>(tokens: &'a ThemeTokens, vertical: bool) -> Element<'a, SettingsMessage> {
    let color = tokens.ui.border_subtle.to_iced();
    let style = move |_: &iced::Theme| container::Style {
        background: Some(color.into()),
        ..container::Style::default()
    };
    let el: Element<'a, SettingsMessage> = if vertical {
        container(space())
            .width(Length::Fixed(tokens.metrics.border_width))
            .height(Length::Fill)
            .style(style)
            .into()
    } else {
        container(space())
            .width(Length::Fill)
            .height(Length::Fixed(tokens.metrics.border_width))
            .style(style)
            .into()
    };
    el
}

/// Card container with `card_surface` tokens.
pub fn card<'a>(
    tokens: &'a ThemeTokens,
    title: &'a str,
    description: &'a str,
    body: Element<'a, SettingsMessage>,
) -> Element<'a, SettingsMessage> {
    let s = tokens.ui_scale;
    let header = Column::new()
        .spacing(2.0 * s)
        .push(
            text(title)
                .size(style::FONT_PRIMARY * s)
                .font(Font {
                    weight: iced::font::Weight::Semibold,
                    ..fonts::GEIST
                })
                .color(tokens.ui.text_primary.to_iced()),
        )
        .push(
            text(description)
                .size(style::FONT_HUD * s)
                .font(fonts::GEIST)
                .color(tokens.ui.text_secondary.to_iced()),
        );
    container(Column::new().spacing(8.0 * s).push(header).push(body))
        .width(Length::Fill)
        .padding(12.0 * s)
        .style(|_| style::card_surface(tokens))
        .into()
}

/// Title/description row with a right-aligned control; inline errors stay under the control.
pub fn row<'a>(
    tokens: &'a ThemeTokens,
    title: &'a str,
    description: &'a str,
    control: Element<'a, SettingsMessage>,
) -> Element<'a, SettingsMessage> {
    let s = tokens.ui_scale;
    let labels = Column::new()
        .spacing(1.0 * s)
        .width(Length::Fill)
        .push(
            text(title)
                .size(style::FONT_CONTROL * s)
                .font(fonts::GEIST)
                .color(tokens.ui.text_primary.to_iced()),
        )
        .push(
            text(description)
                .size(style::FONT_HUD * s)
                .font(fonts::GEIST)
                .color(tokens.ui.text_secondary.to_iced()),
        );
    Row::new()
        .spacing(12.0 * s)
        .align_y(Alignment::Center)
        .push(labels)
        .push(container(control).width(Length::Shrink))
        .into()
}

pub fn inline_error<'a>(tokens: &'a ThemeTokens, message: &'a str) -> Element<'a, SettingsMessage> {
    let s = tokens.ui_scale;
    text(message)
        .size(style::FONT_HUD * s)
        .font(fonts::GEIST)
        .color(tokens.ui.danger.to_iced())
        .into()
}

pub fn text_field<'a>(
    state: &'a SettingsModalState,
    tokens: &'a ThemeTokens,
    field: SettingsField,
    placeholder: &'a str,
    width: f32,
) -> Element<'a, SettingsMessage> {
    let s = tokens.ui_scale;
    let input = text_input(placeholder, state.text(field))
        .size(style::FONT_CONTROL * s)
        .width(Length::Fixed(width * s))
        .padding([4.0 * s, 6.0 * s])
        .on_input(move |value| SettingsMessage::TextChanged(field, value))
        .style(move |_, status| {
            style::input_numeric(tokens, matches!(status, text_input::Status::Focused { .. }))
        });
    let mut column = Column::new().spacing(2.0 * s).push(input);
    if let Some(error) = state.error(field) {
        column = column.push(inline_error(tokens, error));
    }
    column.into()
}

pub fn pick<'a, T>(
    tokens: &'a ThemeTokens,
    options: Vec<T>,
    selected: Option<T>,
    on_select: impl Fn(T) -> SettingsMessage + 'a,
    width: f32,
) -> Element<'a, SettingsMessage>
where
    T: ToString + Clone + PartialEq + 'a,
{
    let s = tokens.ui_scale;
    pick_list(options, selected, on_select)
        .text_size(style::FONT_CONTROL * s)
        .padding([4.0 * s, 6.0 * s])
        .width(Length::Fixed(width * s))
        .style(move |_, status| {
            style::pick_list_style(tokens, !matches!(status, pick_list::Status::Active))
        })
        .into()
}

pub fn option_button<'a>(
    tokens: &'a ThemeTokens,
    label: &'a str,
    active: bool,
    message: SettingsMessage,
) -> Element<'a, SettingsMessage> {
    let s = tokens.ui_scale;
    button(
        text(label)
            .size(style::FONT_CONTROL * s)
            .font(fonts::GEIST)
            .wrapping(text::Wrapping::None),
    )
    .height(Length::Fixed(style::CONTROL_HEIGHT * s))
    .padding([0.0, 8.0 * s])
    .on_press(message)
    .style(move |_, status| style::button_segment(tokens, active, status))
    .into()
}

pub fn toggle<'a>(
    tokens: &'a ThemeTokens,
    active: bool,
    message: SettingsMessage,
) -> Element<'a, SettingsMessage> {
    let s = tokens.ui_scale;
    button(
        text(if active { "Enabled" } else { "Disabled" })
            .size(style::FONT_CONTROL * s)
            .font(fonts::GEIST_MONO)
            .wrapping(text::Wrapping::None),
    )
    .height(Length::Fixed(style::CONTROL_HEIGHT * s))
    .width(Length::Fixed(84.0 * s))
    .padding([0.0, 6.0 * s])
    .on_press(message)
    .style(move |_, status| style::button_segment(tokens, active, status))
    .into()
}

/// Auto / MiB limit editor with inline validation on the numeric field.
pub fn limit_control<'a>(
    state: &'a SettingsModalState,
    tokens: &'a ThemeTokens,
    field: LimitField,
) -> Element<'a, SettingsMessage> {
    let s = tokens.ui_scale;
    let value = field.get(&state.draft);
    let manual = matches!(value, kerframe_core::MemoryLimit::MiB(_));
    let options = vec!["Auto", "MiB"];
    let picker = pick(
        tokens,
        options,
        Some(if manual { "MiB" } else { "Auto" }),
        move |choice: &'static str| SettingsMessage::SetLimitMode {
            field,
            manual: choice == "MiB",
        },
        82.0,
    );
    let mut control = Row::new()
        .spacing(6.0 * s)
        .align_y(Alignment::Start)
        .push(picker);
    if manual {
        control = control.push(text_field(
            state,
            tokens,
            field.settings_field(),
            "MiB",
            96.0,
        ));
    }
    control.into()
}

pub fn warning_banner<'a>(
    tokens: &'a ThemeTokens,
    reasons: Vec<&'a str>,
) -> Element<'a, SettingsMessage> {
    let s = tokens.ui_scale;
    let warning = tokens.ui.warning.to_iced();
    let body = Column::new()
        .spacing(1.0 * s)
        .width(Length::Fill)
        .push(
            text("Restart required")
                .size(style::FONT_CONTROL * s)
                .font(Font {
                    weight: iced::font::Weight::Semibold,
                    ..fonts::GEIST
                })
                .color(warning),
        )
        .extend(reasons.into_iter().map(|reason| {
            text(reason)
                .size(style::FONT_HUD * s)
                .font(fonts::GEIST)
                .color(tokens.ui.text_secondary.to_iced())
                .into()
        }));
    container(body)
        .width(Length::Fill)
        .padding([8.0 * s, 12.0 * s])
        .style(move |_| container::Style {
            text_color: Some(warning),
            background: Some(tokens.ui.bg_surface.to_iced().into()),
            border: iced::Border {
                color: warning,
                width: tokens.metrics.border_width,
                radius: tokens.metrics.radius_sm.into(),
            },
            ..container::Style::default()
        })
        .into()
}

fn sidebar<'a>(
    state: &'a SettingsModalState,
    tokens: &'a ThemeTokens,
) -> Element<'a, SettingsMessage> {
    let s = tokens.ui_scale;
    let mut list = Column::new().spacing(2.0 * s).width(Length::Fill);
    for tab in SettingsTab::ALL {
        let active = state.tab == tab;
        let label = text(tab.label())
            .size(style::FONT_CONTROL * s)
            .font(fonts::GEIST)
            .wrapping(text::Wrapping::None);
        list = list.push(
            button(
                container(label)
                    .width(Length::Fill)
                    .align_y(Alignment::Center),
            )
            .width(Length::Fill)
            .height(Length::Fixed(style::CONTROL_HEIGHT * s))
            .padding([0.0, 8.0 * s])
            .on_press(SettingsMessage::SelectTab(tab))
            .style(move |_, status| style::button_segment(tokens, active, status)),
        );
    }
    container(list)
        .width(Length::Fixed(SIDEBAR_WIDTH * s))
        .height(Length::Fill)
        .padding([10.0 * s, 8.0 * s])
        .into()
}

/// Adaptive modal dimensions from `DESIGN_SYSTEM.md` 3.10a.
#[must_use]
pub fn modal_dimensions(window_size: iced::Size) -> iced::Size {
    iced::Size::new(
        (window_size.width - 48.0).clamp(680.0, 920.0),
        (window_size.height - 48.0).clamp(460.0, 660.0),
    )
}

/// Adaptive modal shell: `width=(win_w-48).clamp(680,920)`,
/// `height=(win_h-48).clamp(460,660)` with a 196px sidebar and scrollable tab pane.
pub fn modal_shell<'a>(
    state: &'a SettingsModalState,
    tokens: &'a ThemeTokens,
    window_size: iced::Size,
    tab_content: Element<'a, SettingsMessage>,
) -> Element<'a, SettingsMessage> {
    let s = tokens.ui_scale;
    let dimensions = modal_dimensions(window_size);
    let width = dimensions.width;
    let height = dimensions.height;
    let title: Column<'_, SettingsMessage, iced::Theme, iced::Renderer> = iced::widget::column![
        text("Settings")
            .size(style::FONT_PRIMARY * s)
            .font(Font {
                weight: iced::font::Weight::Semibold,
                ..fonts::GEIST
            })
            .color(tokens.ui.text_primary.to_iced()),
        text(state.tab.label())
            .size(style::FONT_HUD * s)
            .font(fonts::GEIST_MONO)
            .color(tokens.ui.text_secondary.to_iced()),
    ]
    .spacing(1.0 * s);
    let header = Row::new()
        .spacing(8.0 * s)
        .align_y(Alignment::Center)
        .push(container(title).width(Length::Fill))
        .push(
            button(
                text("Reset Tab")
                    .size(style::FONT_CONTROL * s)
                    .font(fonts::GEIST),
            )
            .height(Length::Fixed(style::CONTROL_HEIGHT * s))
            .padding([0.0, 8.0 * s])
            .on_press(SettingsMessage::ResetTab)
            .style(move |_, status| style::button_secondary(tokens, status)),
        )
        .push(
            button(text("×").size(style::FONT_PRIMARY * s).font(fonts::GEIST))
                .width(Length::Fixed(style::CONTROL_HEIGHT * s))
                .height(Length::Fixed(style::CONTROL_HEIGHT * s))
                .padding(0)
                .on_press(SettingsMessage::Close)
                .style(move |_, status| style::button_ghost(tokens, status)),
        );
    let header: Element<'_, SettingsMessage> = container(header)
        .width(Length::Fill)
        .padding([10.0 * s, 12.0 * s])
        .into();

    let mut body_column = Column::new().width(Length::Fill).height(Length::Fill);
    body_column = body_column.push(header).push(panel_rule(tokens, false));
    let reasons = state.restart_reasons();
    if !reasons.is_empty() {
        body_column = body_column.push(
            container(warning_banner(tokens, reasons))
                .width(Length::Fill)
                .padding([8.0 * s, 12.0 * s]),
        );
    }
    let pane = scrollable(
        container(tab_content)
            .width(Length::Fill)
            .padding([12.0 * s, 14.0 * s]),
    )
    .height(Length::Fill);
    let workspace = Row::new()
        .width(Length::Fill)
        .height(Length::Fill)
        .push(sidebar(state, tokens))
        .push(panel_rule(tokens, true))
        .push(container(pane).width(Length::Fill).height(Length::Fill));
    body_column = body_column.push(workspace);

    container(body_column)
        .width(Length::Fixed(width))
        .height(Length::Fixed(height))
        .clip(true)
        .style(|_| style::modal_card(tokens))
        .into()
}
