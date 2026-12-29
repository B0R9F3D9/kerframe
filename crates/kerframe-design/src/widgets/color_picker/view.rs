//! Iced views for the inline color trigger and floating GPU color picker popover.

use std::sync::Arc;

use iced::widget::{
    button, column, container, row, scrollable, shader, space, text, text_input, tooltip,
};
use iced::{Alignment, Element, Fill, Length, Point, Rectangle, Size};

use super::channel::{ChannelField, channel_input_id};
use super::hsv::{format_hex, parse_hex_rgba};
use super::primitive::PickerTheme;
use super::program::{AreaProgram, SwatchProgram};
use super::{ChannelId, ColorPickerEvent, DragArea, Hsva, OpenPicker, PickerTarget, Rgba};
use crate::fonts;
use crate::style;
use crate::theme::ThemeTokens;

const CARD_WIDTH: f32 = 240.0;
const CARD_PADDING: f32 = 10.0;
const CARD_SPACING: f32 = 8.0;
const SV_HEIGHT: f32 = 132.0;
const STRIP_HEIGHT: f32 = 12.0;
const COMPARE_ROW_HEIGHT: f32 = 24.0;
const PRESET_SIZE: f32 = 18.0;
const SWATCH_SIZE: f32 = 18.0;
const CARD_MARGIN: f32 = 8.0;
const CARD_GAP: f32 = 8.0;

fn card_desired_height(show_alpha: bool, scale: f32) -> f32 {
    let items = if show_alpha { 6.0 } else { 5.0 };
    let content = SV_HEIGHT
        + STRIP_HEIGHT
        + if show_alpha { STRIP_HEIGHT } else { 0.0 }
        + COMPARE_ROW_HEIGHT
        + COMPARE_ROW_HEIGHT
        + PRESET_SIZE;
    (CARD_PADDING * 2.0 + content + CARD_SPACING * (items - 1.0)) * scale
}

/// Computes the clamped popover origin and card size in logical pixels.
#[must_use]
pub fn popover_geometry(
    viewport: Size,
    anchor: Rectangle,
    show_alpha: bool,
    scale: f32,
    inspector_left: f32,
    top_inset: f32,
    bottom_inset: f32,
) -> (Point, Size) {
    let margin = CARD_MARGIN * scale;
    let width = (CARD_WIDTH * scale).min((viewport.width - 2.0 * margin).max(1.0));
    let available_height = (viewport.height - top_inset - bottom_inset).max(1.0);
    let height = card_desired_height(show_alpha, scale).min(available_height);
    let max_x = (viewport.width - width - margin).max(margin);
    let preferred_x = inspector_left - width - CARD_GAP * scale;
    let x = preferred_x.clamp(margin, max_x);
    let max_y = (viewport.height - bottom_inset - height).max(top_inset);
    let preferred_y = anchor.y + anchor.height * 0.5 - height * 0.5;
    let y = preferred_y.clamp(top_inset, max_y);
    (Point::new(x, y), Size::new(width, height))
}

#[must_use]
pub fn color_swatch_trigger<'a, M: 'a, Target: PickerTarget>(
    tokens: &ThemeTokens,
    target: Target,
    color: Rgba,
    active: bool,
    on_event: Arc<dyn Fn(ColorPickerEvent<Target>) -> M + Send + Sync>,
) -> Element<'a, M> {
    let s = tokens.ui_scale;
    let theme = PickerTheme::from_tokens(tokens);
    shader(SwatchProgram::trigger(
        target, color, active, theme, on_event,
    ))
    .width(Length::Fixed(SWATCH_SIZE * s))
    .height(Length::Fixed(SWATCH_SIZE * s))
    .into()
}

fn hex_field_input_id<Target: PickerTarget>(target: &Target) -> iced::widget::Id {
    iced::widget::Id::from(format!("color-field-hex:{}", target.key()))
}

#[must_use]
pub fn color_field_row<'a, M: 'a + Clone, Target: PickerTarget>(
    tokens: &ThemeTokens,
    label: &'a str,
    target: Target,
    color: Rgba,
    draft: Option<&str>,
    open: bool,
    on_event: &Arc<dyn Fn(ColorPickerEvent<Target>) -> M + Send + Sync>,
) -> Element<'a, M> {
    let on_event = Arc::clone(on_event);
    let s = tokens.ui_scale;
    let show_alpha = target.show_alpha();
    let placeholder = if show_alpha { "#RRGGBBAA" } else { "#RRGGBB" };
    let value = draft
        .map(str::to_owned)
        .unwrap_or_else(|| format_hex(color, show_alpha));
    let input_events = Arc::clone(&on_event);
    let input_target = target.clone();
    let submit_target = target.clone();
    let input_tokens = tokens.clone();
    let input = text_input(placeholder, &value)
        .id(hex_field_input_id(&target))
        .size(style::FONT_HUD * s)
        .font(fonts::GEIST_MONO)
        .padding([2. * s, 5. * s])
        .on_input(move |text| {
            (input_events)(ColorPickerEvent::HexFieldInput {
                target: input_target.clone(),
                text,
            })
        })
        .on_submit((on_event)(ColorPickerEvent::HexFieldSubmit {
            target: submit_target,
        }))
        .style(move |_, status| {
            style::input_numeric(
                &input_tokens,
                matches!(status, text_input::Status::Focused { .. }),
            )
        });
    let reset: Element<'a, M> = if rgba_differs(color, target.default_color()) {
        let reset_events = Arc::clone(&on_event);
        let reset_target = target.clone();
        let reset_tokens = tokens.clone();
        let reset_button: iced::widget::Button<'_, M> = button(
            text("↺")
                .size(12. * s)
                .color(reset_tokens.ui.text_secondary.to_iced()),
        )
        .width(Length::Fixed(16. * s))
        .height(Length::Fixed(16. * s))
        .padding(0)
        .on_press((reset_events)(ColorPickerEvent::Reset {
            target: reset_target,
        }))
        .style(move |_: &iced::Theme, status| style::button_ghost(&reset_tokens, status));
        reset_button.into()
    } else {
        space().width(Length::Fixed(16. * s)).into()
    };
    let trigger = color_swatch_trigger(tokens, target, color, open, Arc::clone(&on_event));
    row![
        text(label)
            .size(12. * s)
            .width(Length::Fixed(84. * s))
            .wrapping(text::Wrapping::None)
            .color(tokens.ui.text_secondary.to_iced()),
        reset,
        container(input).width(Fill),
        trigger,
    ]
    .spacing(4. * s)
    .align_y(Alignment::Center)
    .height(Length::Fixed(style::CONTROL_HEIGHT * s))
    .into()
}

fn rgba_differs(left: Rgba, right: Rgba) -> bool {
    (left.r - right.r).abs() > 1e-3
        || (left.g - right.g).abs() > 1e-3
        || (left.b - right.b).abs() > 1e-3
        || (left.a - right.a).abs() > 1e-3
}

fn area_program<M, Target: PickerTarget>(
    area: DragArea,
    hsva: Hsva,
    theme: PickerTheme,
    on_event: &Arc<dyn Fn(ColorPickerEvent<Target>) -> M + Send + Sync>,
) -> AreaProgram<M, Target> {
    AreaProgram::new(area, hsva, theme, Arc::clone(on_event))
}

fn preset_colors(show_alpha: bool) -> [Rgba; 8] {
    let colors = [
        "#000000",
        "#FFFFFF",
        "#808080",
        "#00FF00",
        "#0000FF",
        "#EF4444",
        "#F59E0B",
        if show_alpha { "#00000000" } else { "#06B6D4" },
    ];
    colors.map(|value| parse_hex_rgba(value).unwrap_or(Rgba::TRANSPARENT))
}

#[must_use]
pub fn color_picker_card<'a, M: 'a + Clone, Target: PickerTarget, Token>(
    tokens: &ThemeTokens,
    picker: &OpenPicker<Target, Token>,
    card_size: Size,
    on_event: &Arc<dyn Fn(ColorPickerEvent<Target>) -> M + Send + Sync>,
) -> Element<'a, M> {
    let on_event = Arc::clone(on_event);
    let s = tokens.ui_scale;
    let show_alpha = picker.target.show_alpha();
    let hsva = picker.hsva;
    let theme = PickerTheme::from_tokens(tokens);

    let sv = shader(area_program(DragArea::Sv, hsva, theme, &on_event))
        .width(Fill)
        .height(Length::Fixed(SV_HEIGHT * s));
    let hue = shader(area_program(DragArea::Hue, hsva, theme, &on_event))
        .width(Fill)
        .height(Length::Fixed(STRIP_HEIGHT * s));

    let alpha = show_alpha.then(|| {
        shader(area_program(DragArea::Alpha, hsva, theme, &on_event))
            .width(Fill)
            .height(Length::Fixed(STRIP_HEIGHT * s))
    });

    let compare_row = picker_compare_row(tokens, picker, &on_event);
    let channels_row = picker_channel_row(tokens, picker, &on_event);
    let presets_row = picker_presets_row(tokens, picker, &on_event);
    let mut content = column![sv, hue].spacing(CARD_SPACING * s).width(Fill);
    if let Some(alpha) = alpha {
        content = content.push(alpha);
    }
    content = content
        .push(compare_row)
        .push(channels_row)
        .push(presets_row);

    let scroll_tokens = tokens.clone();
    let scroller = scrollable(content)
        .direction(scrollable::Direction::Vertical(
            scrollable::Scrollbar::new()
                .width(4. * s)
                .scroller_width(4. * s)
                .margin(1. * s),
        ))
        .height(Fill)
        .width(Fill)
        .style(move |theme, status| {
            let mut bar = style::thin_scrollbar(&scroll_tokens, theme, status);
            bar.vertical_rail.scroller.background = scroll_tokens
                .ui
                .text_secondary
                .to_iced()
                .scale_alpha(0.45)
                .into();
            bar
        });
    let card_tokens = tokens.clone();
    container(scroller)
        .padding(CARD_PADDING * s)
        .width(Length::Fixed(card_size.width))
        .height(Length::Fixed(card_size.height))
        .clip(true)
        .style(move |_| style::modal_card(&card_tokens))
        .into()
}
fn picker_compare_row<'a, M: 'a + Clone, Target: PickerTarget, Token>(
    tokens: &ThemeTokens,
    picker: &OpenPicker<Target, Token>,
    on_event: &Arc<dyn Fn(ColorPickerEvent<Target>) -> M + Send + Sync>,
) -> Element<'a, M> {
    let on_event = Arc::clone(on_event);
    let s = tokens.ui_scale;
    let show_alpha = picker.target.show_alpha();
    let current = if show_alpha {
        picker.hsva.to_rgba()
    } else {
        picker.hsva.with_alpha(1.0).to_rgba()
    };
    let original = if show_alpha {
        picker.initial_hsva.to_rgba()
    } else {
        picker.initial_hsva.with_alpha(1.0).to_rgba()
    };
    let theme = PickerTheme::from_tokens(tokens);
    let split = shader(SwatchProgram::split(
        original,
        current,
        theme,
        Arc::clone(&on_event),
    ))
    .width(Length::Fixed(40. * s))
    .height(Length::Fixed(22. * s));
    let tip_tokens = tokens.clone();
    let split: Element<'a, M> = tooltip(
        split,
        text("Revert to original color")
            .size(style::FONT_HUD * s)
            .color(tip_tokens.ui.text_primary.to_iced()),
        tooltip::Position::Top,
    )
    .style(move |_| style::tooltip_box(&tip_tokens))
    .into();

    let hex_text = picker
        .hex_draft
        .clone()
        .unwrap_or_else(|| format_hex(current, show_alpha));
    let placeholder = if show_alpha { "#RRGGBBAA" } else { "#RRGGBB" };
    let hex_events = Arc::clone(&on_event);
    let hex_tokens = tokens.clone();
    let hex_input = text_input(placeholder, &hex_text)
        .id(iced::widget::Id::from("color-picker-hex"))
        .size(style::FONT_HUD * s)
        .font(fonts::GEIST_MONO)
        .padding([2. * s, 5. * s])
        .on_input(move |text| (hex_events)(ColorPickerEvent::HexInput(text)))
        .on_submit((on_event)(ColorPickerEvent::HexSubmit))
        .style(move |_, status| {
            style::input_numeric(
                &hex_tokens,
                matches!(status, text_input::Status::Focused { .. }),
            )
        });
    let mode_events = Arc::clone(&on_event);
    let mode_tokens = tokens.clone();
    let mode_button = button(
        text(picker.channel_mode.label())
            .size(style::FONT_HUD * s)
            .font(fonts::GEIST_MONO)
            .color(mode_tokens.ui.text_secondary.to_iced()),
    )
    .height(Length::Fixed(22. * s))
    .padding([0., 6. * s])
    .on_press((mode_events)(ColorPickerEvent::ToggleChannelMode))
    .style(move |_, status| style::button_secondary(&mode_tokens, status));
    row![split, container(hex_input).width(Fill), mode_button]
        .spacing(6. * s)
        .align_y(Alignment::Center)
        .height(Length::Fixed(COMPARE_ROW_HEIGHT * s))
        .into()
}

fn picker_channel_row<'a, M: 'a + Clone, Target: PickerTarget, Token>(
    tokens: &ThemeTokens,
    picker: &OpenPicker<Target, Token>,
    on_event: &Arc<dyn Fn(ColorPickerEvent<Target>) -> M + Send + Sync>,
) -> Element<'a, M> {
    let on_event = Arc::clone(on_event);
    let s = tokens.ui_scale;
    let show_alpha = picker.target.show_alpha();
    let hsva = picker.hsva;
    let mut channel_items: Vec<Element<'a, M>> = Vec::new();
    for channel in ChannelId::channels(picker.channel_mode, show_alpha) {
        let editing = picker.editing_channel == Some(channel);
        let draft = if editing {
            picker
                .channel_draft
                .clone()
                .unwrap_or_else(|| channel.format_value(hsva, picker.channel_mode))
        } else {
            channel.format_value(hsva, picker.channel_mode)
        };
        let input_events = Arc::clone(&on_event);
        let input_tokens = tokens.clone();
        let input_channel = channel;
        let input: Element<'a, M> = text_input("", &draft)
            .id(channel_input_id(channel))
            .size(style::FONT_HUD * s)
            .font(fonts::GEIST_MONO)
            .padding([2. * s, 4. * s])
            .on_input(move |text| {
                (input_events)(ColorPickerEvent::ChannelTextInput {
                    channel: input_channel,
                    text,
                })
            })
            .on_submit((on_event)(ColorPickerEvent::ChannelTextSubmit { channel }))
            .style(move |_, status| {
                style::input_numeric(
                    &input_tokens,
                    matches!(status, text_input::Status::Focused { .. }),
                )
            })
            .into();
        let field: Element<'a, M> = Element::new(ChannelField {
            tokens: tokens.clone(),
            channel,
            mode: picker.channel_mode,
            hsva,
            value: channel.display_value(hsva, picker.channel_mode),
            editing,
            input,
            on_event: Arc::clone(&on_event),
        });
        channel_items.push(container(field).width(Fill).into());
    }
    let mut channels_row = row![]
        .spacing(4. * s)
        .align_y(Alignment::Center)
        .height(Length::Fixed(style::CONTROL_HEIGHT * s));
    for item in channel_items {
        channels_row = channels_row.push(item);
    }

    channels_row.into()
}

fn picker_presets_row<'a, M: 'a + Clone, Target: PickerTarget, Token>(
    tokens: &ThemeTokens,
    picker: &OpenPicker<Target, Token>,
    on_event: &Arc<dyn Fn(ColorPickerEvent<Target>) -> M + Send + Sync>,
) -> Element<'a, M> {
    let on_event = Arc::clone(on_event);
    let s = tokens.ui_scale;
    let show_alpha = picker.target.show_alpha();
    let current = if show_alpha {
        picker.hsva.to_rgba()
    } else {
        picker.hsva.with_alpha(1.0).to_rgba()
    };
    let theme = PickerTheme::from_tokens(tokens);
    let mut presets_row = row![].spacing(5. * s).align_y(Alignment::Center);
    for preset in preset_colors(show_alpha) {
        let active = !rgba_differs(current, preset);
        let swatch = shader(SwatchProgram::preset(
            preset,
            active,
            theme,
            Arc::clone(&on_event),
        ))
        .width(Length::Fixed(PRESET_SIZE * s))
        .height(Length::Fixed(PRESET_SIZE * s));
        presets_row = presets_row.push(swatch);
    }

    presets_row.into()
}
