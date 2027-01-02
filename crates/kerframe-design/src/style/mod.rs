//! Pure `iced` style functions driven exclusively by [`ThemeTokens`].

use crate::fonts::GEIST;
use iced::widget::scrollable;
use iced::widget::{Row, button, container, pick_list, slider, text, text_input, toggler, tooltip};
use iced::{Alignment, Background, Border, Element, Fill, Shadow};

use crate::theme::{ThemeTokens, UiTokens};

#[must_use]
pub fn positive_scale(ui_scale: f32) -> f32 {
    if ui_scale.is_finite() && ui_scale > 0.0 {
        ui_scale
    } else {
        1.0
    }
}

/// Shared control sizing and typography scale from `DESIGN_SYSTEM.md` §1.
pub const CONTROL_HEIGHT: f32 = 24.0;
pub const COMPACT_HEIGHT: f32 = 22.0;
pub const MODAL_HEIGHT: f32 = 28.;
pub const FONT_HUD: f32 = 11.0;
pub const FONT_CONTROL: f32 = 12.0;
pub const FONT_PRIMARY: f32 = 13.0;

fn radius(tokens: &ThemeTokens, value: f32) -> f32 {
    value * tokens.ui_scale
}

fn border(tokens: &ThemeTokens, color: iced::Color) -> Border {
    Border {
        color,
        width: tokens.metrics.border_width,
        radius: radius(tokens, tokens.metrics.radius_sm).into(),
    }
}

fn button_style(
    tokens: &ThemeTokens,
    background: iced::Color,
    text: iced::Color,
    border_color: iced::Color,
) -> button::Style {
    button::Style {
        background: Some(Background::Color(background)),
        text_color: text,
        border: border(tokens, border_color),
        shadow: Shadow::default(),
        snap: true,
    }
}

/// Vertically centered single-line label for fixed-height buttons.
#[must_use]
pub fn button_label<'a, Message: 'a>(
    label: &'a str,
    size: f32,
    font: Option<iced::Font>,
    center_x: bool,
) -> Element<'a, Message> {
    let mut label = text(label).size(size).wrapping(text::Wrapping::None);
    if let Some(font) = font {
        label = label.font(font);
    }
    let mut content = container(label).height(Fill).align_y(Alignment::Center);
    if center_x {
        content = content.width(Fill).align_x(Alignment::Center);
    }
    content.into()
}

#[must_use]
pub fn button_primary(tokens: &ThemeTokens, status: button::Status) -> button::Style {
    let ui = &tokens.ui;
    let (background, text) = match status {
        button::Status::Active | button::Status::Pressed => {
            (ui.accent.to_iced(), ui.accent_foreground.to_iced())
        }
        button::Status::Hovered => (
            ui.accent.to_iced().scale_alpha(0.9),
            ui.accent_foreground.to_iced(),
        ),
        button::Status::Disabled => (ui.bg_hover.to_iced(), ui.text_secondary.to_iced()),
    };
    button_style(tokens, background, text, background)
}

#[must_use]
pub fn selected(tokens: &ThemeTokens, status: button::Status) -> button::Style {
    button_segment(tokens, true, status)
}

/// Active item inside a segmented control: soft fill, primary text, no outline.
#[must_use]
pub fn button_segment(tokens: &ThemeTokens, active: bool, status: button::Status) -> button::Style {
    let ui = &tokens.ui;
    let border = Border {
        color: iced::Color::TRANSPARENT,
        width: tokens.metrics.border_width,
        radius: radius(tokens, tokens.metrics.radius_sm).into(),
    };
    if active {
        let text = match status {
            button::Status::Disabled => ui.text_muted.to_iced(),
            _ => ui.text_primary.to_iced(),
        };
        return button::Style {
            background: Some(Background::Color(ui.bg_hover.to_iced())),
            text_color: text,
            border,
            shadow: Shadow::default(),
            snap: true,
        };
    }
    match status {
        button::Status::Active | button::Status::Pressed | button::Status::Disabled => {
            button::Style {
                background: None,
                text_color: ui.text_muted.to_iced(),
                border,
                shadow: Shadow::default(),
                snap: true,
            }
        }
        button::Status::Hovered => button::Style {
            background: Some(Background::Color(ui.bg_hover.to_iced())),
            text_color: ui.text_primary.to_iced(),
            border,
            shadow: Shadow::default(),
            snap: true,
        },
    }
}

/// Toggle button outside a segmented control. Active toggles use a quiet surface fill
/// instead of the stronger segmented selection so mutually exclusive tools stay distinct.
#[must_use]
pub fn button_toggle(tokens: &ThemeTokens, active: bool, status: button::Status) -> button::Style {
    if !active {
        return button_ghost(tokens, status);
    }
    let ui = &tokens.ui;
    let (background, text) = match status {
        button::Status::Hovered => (ui.bg_hover.to_iced(), ui.text_primary.to_iced()),
        button::Status::Disabled => (ui.bg_surface.to_iced(), ui.text_muted.to_iced()),
        button::Status::Active | button::Status::Pressed => {
            (ui.bg_surface.to_iced(), ui.text_primary.to_iced())
        }
    };
    let border = Border {
        color: iced::Color::TRANSPARENT,
        width: tokens.metrics.border_width,
        radius: radius(tokens, tokens.metrics.radius_sm).into(),
    };
    button::Style {
        background: Some(Background::Color(background)),
        text_color: text,
        border,
        shadow: Shadow::default(),
        snap: true,
    }
}
/// Warning/accent toggle used by preview-only `Bypass All FX`.
#[must_use]
pub fn button_warning_toggle(
    tokens: &ThemeTokens,
    active: bool,
    status: button::Status,
) -> button::Style {
    if !active {
        return button_toggle(tokens, false, status);
    }
    let ui = &tokens.ui;
    let (background, text) = match status {
        button::Status::Hovered => (ui.warning.to_iced().scale_alpha(0.9), ui.bg_base.to_iced()),
        button::Status::Disabled => (ui.bg_surface.to_iced(), ui.text_muted.to_iced()),
        button::Status::Active | button::Status::Pressed => {
            (ui.warning.to_iced(), ui.bg_base.to_iced())
        }
    };
    let border = Border {
        color: ui.warning.to_iced(),
        width: tokens.metrics.border_width,
        radius: radius(tokens, tokens.metrics.radius_sm).into(),
    };
    button::Style {
        background: Some(Background::Color(background)),
        text_color: text,
        border,
        shadow: Shadow::default(),
        snap: true,
    }
}

#[must_use]
pub fn button_secondary(tokens: &ThemeTokens, status: button::Status) -> button::Style {
    let ui = &tokens.ui;
    let (background, text) = match status {
        button::Status::Active | button::Status::Pressed => {
            (ui.bg_surface.to_iced(), ui.text_primary.to_iced())
        }
        button::Status::Hovered => (ui.bg_hover.to_iced(), ui.text_primary.to_iced()),
        button::Status::Disabled => (ui.bg_surface.to_iced(), ui.text_muted.to_iced()),
    };
    button_style(tokens, background, text, ui.border_strong.to_iced())
}

#[must_use]
pub fn button_ghost(tokens: &ThemeTokens, status: button::Status) -> button::Style {
    let ui = &tokens.ui;
    let border = Border {
        color: iced::Color::TRANSPARENT,
        width: tokens.metrics.border_width,
        radius: radius(tokens, tokens.metrics.radius_sm).into(),
    };
    match status {
        button::Status::Active | button::Status::Pressed => button::Style {
            background: None,
            text_color: ui.text_secondary.to_iced(),
            border,
            shadow: Shadow::default(),
            snap: true,
        },
        button::Status::Hovered => button::Style {
            background: Some(Background::Color(ui.bg_hover.to_iced())),
            text_color: ui.text_primary.to_iced(),
            border,
            shadow: Shadow::default(),
            snap: true,
        },
        button::Status::Disabled => button::Style {
            background: None,
            text_color: ui.text_muted.to_iced(),
            border,
            shadow: Shadow::default(),
            snap: true,
        },
    }
}

#[must_use]
pub fn button_danger(tokens: &ThemeTokens, status: button::Status) -> button::Style {
    let ui = &tokens.ui;
    let (background, text) = match status {
        button::Status::Active | button::Status::Pressed => {
            (ui.danger.to_iced(), ui.bg_base.to_iced())
        }
        button::Status::Hovered => (ui.danger.to_iced().scale_alpha(0.9), ui.bg_base.to_iced()),
        button::Status::Disabled => (ui.bg_hover.to_iced(), ui.text_secondary.to_iced()),
    };
    button_style(tokens, background, text, background)
}

fn container_style(
    tokens: &ThemeTokens,
    background: iced::Color,
    border_color: iced::Color,
    corner_radius: f32,
    text: iced::Color,
) -> container::Style {
    container::Style {
        text_color: Some(text),
        background: Some(Background::Color(background)),
        border: Border {
            color: border_color,
            width: tokens.metrics.border_width,
            radius: radius(tokens, corner_radius).into(),
        },
        shadow: Shadow::default(),
        snap: true,
    }
}

#[must_use]
pub fn panel_container(tokens: &ThemeTokens) -> container::Style {
    container::Style {
        background: Some(tokens.ui.bg_panel.to_iced().into()),
        text_color: Some(tokens.ui.text_primary.to_iced()),
        ..Default::default()
    }
}

#[must_use]
pub fn card_surface(tokens: &ThemeTokens) -> container::Style {
    container_style(
        tokens,
        tokens.ui.bg_surface.to_iced(),
        tokens.ui.border_subtle.to_iced(),
        tokens.metrics.radius_sm,
        tokens.ui.text_primary.to_iced(),
    )
}

#[must_use]
pub fn modal_card(tokens: &ThemeTokens) -> container::Style {
    container_style(
        tokens,
        tokens.ui.bg_panel.to_iced(),
        tokens.ui.border_strong.to_iced(),
        tokens.metrics.radius_md,
        tokens.ui.text_primary.to_iced(),
    )
}
#[must_use]
pub fn modal_backdrop(tokens: &ThemeTokens) -> container::Style {
    container::Style {
        background: Some(tokens.ui.bg_base.to_iced().scale_alpha(0.60).into()),
        text_color: Some(tokens.ui.text_primary.to_iced()),
        ..Default::default()
    }
}

#[must_use]
pub fn tooltip_box(tokens: &ThemeTokens) -> container::Style {
    container_style(
        tokens,
        tokens.ui.context_menu_bg.to_iced(),
        tokens.ui.border_strong.to_iced(),
        tokens.metrics.radius_sm,
        tokens.ui.text_primary.to_iced(),
    )
}

#[must_use]
pub fn error_banner(tokens: &ThemeTokens) -> container::Style {
    container_style(
        tokens,
        tokens.ui.bg_panel.to_iced(),
        tokens.ui.danger.to_iced(),
        tokens.metrics.radius_sm,
        tokens.ui.danger.to_iced(),
    )
}

#[must_use]
pub fn segmented_item(tokens: &ThemeTokens, active: bool) -> container::Style {
    let ui = &tokens.ui;
    let (background, border_color, text) = if active {
        (
            ui.bg_hover.to_iced(),
            ui.border_strong.to_iced(),
            ui.text_primary.to_iced(),
        )
    } else {
        (
            ui.bg_surface.to_iced(),
            ui.border_subtle.to_iced(),
            ui.text_secondary.to_iced(),
        )
    };
    container_style(
        tokens,
        background,
        border_color,
        tokens.metrics.radius_sm,
        text,
    )
}

pub fn input_numeric_fn(
    tokens: &ThemeTokens,
) -> impl Fn(&iced::Theme, text_input::Status) -> text_input::Style + '_ {
    move |_, status| input_numeric(tokens, matches!(status, text_input::Status::Focused { .. }))
}

pub fn input_text_fn(
    tokens: &ThemeTokens,
) -> impl Fn(&iced::Theme, text_input::Status) -> text_input::Style + '_ {
    move |_, status| input_text(tokens, matches!(status, text_input::Status::Focused { .. }))
}

#[must_use]
pub fn vertical_scrollbar(scale: f32) -> scrollable::Direction {
    scrollable::Direction::Vertical(
        scrollable::Scrollbar::new()
            .width(6. * scale)
            .scroller_width(6. * scale)
            .margin(2. * scale),
    )
}

#[must_use]
pub fn input_text(tokens: &ThemeTokens, focused: bool) -> text_input::Style {
    let ui: &UiTokens = &tokens.ui;
    let border_color = if focused {
        ui.accent.to_iced()
    } else {
        ui.border_strong.to_iced()
    };
    text_input::Style {
        background: Background::Color(ui.bg_surface.to_iced()),
        border: border(tokens, border_color),
        icon: ui.text_secondary.to_iced(),
        placeholder: ui.text_muted.to_iced(),
        value: ui.text_primary.to_iced(),
        selection: ui.accent.to_iced().scale_alpha(0.35),
    }
}

#[must_use]
pub fn input_numeric(tokens: &ThemeTokens, focused: bool) -> text_input::Style {
    input_text(tokens, focused)
}

#[must_use]
pub fn slider_style(
    tokens: &ThemeTokens,
    _theme: &iced::Theme,
    status: slider::Status,
) -> slider::Style {
    let ui = &tokens.ui;
    let (filled, handle) = match status {
        slider::Status::Active => (ui.accent.to_iced(), ui.accent.to_iced()),
        slider::Status::Hovered => (ui.accent.to_iced().scale_alpha(0.85), ui.accent.to_iced()),
        slider::Status::Dragged => (ui.text_primary.to_iced(), ui.text_primary.to_iced()),
    };
    slider::Style {
        rail: slider::Rail {
            backgrounds: (filled.into(), ui.bg_hover.to_iced().into()),
            width: tokens.metrics.border_width.max(2.0),
            border: border(tokens, ui.border_subtle.to_iced()),
        },
        handle: slider::Handle {
            shape: slider::HandleShape::Circle {
                radius: radius(tokens, tokens.metrics.radius_sm.max(4.0)),
            },
            background: handle.into(),
            border_width: tokens.metrics.border_width,
            border_color: if matches!(status, slider::Status::Dragged) {
                ui.accent.to_iced()
            } else {
                ui.accent_foreground.to_iced()
            },
        },
    }
}

#[must_use]
pub fn pick_list_style(tokens: &ThemeTokens, highlighted: bool) -> pick_list::Style {
    let ui = &tokens.ui;
    pick_list::Style {
        text_color: ui.text_primary.to_iced(),
        placeholder_color: ui.text_muted.to_iced(),
        handle_color: ui.text_secondary.to_iced(),
        background: ui.bg_surface.to_iced().into(),
        border: Border {
            color: if highlighted {
                ui.border_strong.to_iced()
            } else {
                ui.border_subtle.to_iced()
            },
            width: tokens.metrics.border_width,
            radius: radius(tokens, tokens.metrics.radius_sm).into(),
        },
    }
}

pub fn thin_scrollbar(
    t: &ThemeTokens,
    theme: &iced::Theme,
    status: scrollable::Status,
) -> scrollable::Style {
    use scrollable::Status;
    let mut style = scrollable::default(theme, status);
    let background = match status {
        Status::Dragged { .. } => t.ui.text_muted.to_iced(),
        Status::Hovered { .. } => t.ui.border_strong.to_iced().scale_alpha(0.75),
        _ => t.ui.border_strong.to_iced().scale_alpha(0.45),
    };
    let scroller_border = Border::default().rounded(radius(t, t.metrics.radius_sm));
    for rail in [&mut style.vertical_rail, &mut style.horizontal_rail] {
        rail.background = None;
        rail.border = Default::default();
        rail.scroller.background = background.into();
        rail.scroller.border = scroller_border;
    }
    style
}

pub fn hint<'a, M: 'a>(
    t: &'a ThemeTokens,
    control: Element<'a, M>,
    reason: Option<String>,
) -> Element<'a, M> {
    let Some(reason) = reason else { return control };
    tooltip(
        control,
        text(reason).size(FONT_CONTROL * t.ui_scale),
        tooltip::Position::Top,
    )
    .style(move |_| tooltip_box(t))
    .into()
}

pub(crate) fn segment_control<'a, M: Clone + 'a>(
    tokens: &'a ThemeTokens,
    label: &'a str,
    active: bool,
    msg: Option<M>,
) -> iced::widget::Button<'a, M> {
    let s = tokens.ui_scale;
    let enabled = msg.is_some();
    button(button_label(label, FONT_CONTROL * s, Some(GEIST), false))
        .height(COMPACT_HEIGHT * s)
        .padding([0., 6. * s])
        .on_press_maybe(msg)
        .style(move |_, status| {
            button_segment(
                tokens,
                active,
                if enabled {
                    status
                } else {
                    button::Status::Disabled
                },
            )
        })
}

pub fn segment_container<'a, M: 'a>(
    tokens: &'a ThemeTokens,
    items: Element<'a, M>,
) -> Element<'a, M> {
    container(items)
        .padding(2. * tokens.ui_scale)
        .style(move |_| container::Style {
            background: Some(tokens.ui.bg_base.to_iced().into()),
            ..card_surface(tokens)
        })
        .into()
}

pub fn segments<'a, M: Clone + 'a, T: PartialEq + Copy>(
    t: &'a ThemeTokens,
    options: impl IntoIterator<Item = (&'static str, T, Option<String>)>,
    selected: T,
    select: impl Fn(T) -> M,
) -> Element<'a, M> {
    let s = t.ui_scale;
    let mut items = Row::new().spacing(2. * s);
    for (label, v, reason) in options {
        let active = v == selected;
        let enabled = reason.is_none();
        let item = segment_control(t, label, active, enabled.then(|| select(v)));
        items = items.push(hint(t, item.into(), reason));
    }
    segment_container(t, items.into())
}

pub fn toggle<'a, M: 'a>(
    t: &'a ThemeTokens,
    value: bool,
    select: impl Fn(bool) -> M + 'a,
) -> Element<'a, M> {
    toggle_maybe(t, value, Some(select))
}

pub fn toggle_maybe<'a, M: 'a, F: Fn(bool) -> M + 'a>(
    t: &'a ThemeTokens,
    value: bool,
    select: Option<F>,
) -> Element<'a, M> {
    let enabled = select.is_some();
    toggler(value)
        .size(18. * t.ui_scale)
        .on_toggle_maybe(select)
        .style(move |_, status| {
            let ui = &t.ui;
            let hover = matches!(status, toggler::Status::Hovered { .. });
            toggler::Style {
                background: if !enabled {
                    ui.bg_base
                } else if value {
                    ui.accent
                } else if hover {
                    ui.border_strong
                } else {
                    ui.bg_hover
                }
                .to_iced()
                .into(),
                background_border_width: if value && enabled {
                    0.
                } else {
                    t.metrics.border_width
                },
                background_border_color: if !enabled {
                    ui.border_subtle
                } else {
                    ui.border_strong
                }
                .to_iced(),
                foreground: if !enabled {
                    ui.text_muted
                } else if value {
                    ui.accent_foreground
                } else {
                    ui.text_secondary
                }
                .to_iced()
                .into(),
                foreground_border_width: 0.,
                foreground_border_color: iced::Color::TRANSPARENT,
                text_color: None,
                border_radius: None,
                padding_ratio: 0.14,
            }
        })
        .into()
}

pub fn divider<M: 'static>(t: &ThemeTokens, vertical: bool) -> Element<'_, M> {
    let mut line = container(iced::widget::space());
    let w = t.metrics.border_width;
    line = if vertical {
        line.width(w).height(Fill)
    } else {
        line.width(Fill).height(w)
    };
    line.style(move |_| container::Style {
        background: Some(
            t.ui.border_subtle
                .to_iced()
                .scale_alpha(if vertical { 1. } else { 0.65 })
                .into(),
        ),
        ..Default::default()
    })
    .into()
}

#[cfg(test)]
mod tests {
    use iced::widget::button;

    use super::{button_ghost, button_primary, input_text, panel_container, segmented_item};
    use crate::theme::{ThemeOverrides, ThemeRegistry};

    #[test]
    fn styles_use_theme_tokens_and_change_with_theme() -> Result<(), Box<dyn std::error::Error>> {
        let registry = ThemeRegistry::builtin();
        let zinc = registry.resolve("shadcn-zinc", &ThemeOverrides::default())?;
        let oled = registry.resolve("shadcn-oled", &ThemeOverrides::default())?;
        let primary = button_primary(&zinc, button::Status::Active);
        assert_eq!(primary.text_color, zinc.ui.accent_foreground.to_iced());
        assert_eq!(primary.border.radius.top_left, zinc.metrics.radius_sm);
        assert_eq!(
            panel_container(&zinc).text_color,
            Some(zinc.ui.text_primary.to_iced())
        );
        assert_eq!(
            input_text(&zinc, true).border.color,
            zinc.ui.accent.to_iced()
        );
        assert_eq!(
            segmented_item(&zinc, true).text_color,
            Some(zinc.ui.text_primary.to_iced())
        );

        let primary_oled = button_primary(&oled, button::Status::Active);
        assert_eq!(primary_oled.text_color, oled.ui.accent_foreground.to_iced());
        for status in [
            button::Status::Active,
            button::Status::Pressed,
            button::Status::Disabled,
        ] {
            let ghost = button_ghost(&zinc, status);
            assert!(ghost.background.is_none());
            assert_eq!(ghost.border.color, iced::Color::TRANSPARENT);
        }
        let ghost_hovered = button_ghost(&zinc, button::Status::Hovered);
        assert_eq!(
            ghost_hovered.background,
            Some(iced::Background::Color(zinc.ui.bg_hover.to_iced()))
        );
        Ok(())
    }
}
