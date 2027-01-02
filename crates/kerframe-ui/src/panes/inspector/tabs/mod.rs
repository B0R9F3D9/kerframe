//! Shared inspector rows, selectors and collapsible sections.

pub(crate) mod audio;
pub(crate) mod color;
pub(crate) mod effects;
pub(crate) mod file_info;
pub(crate) mod video;

use super::InspectorHost;
use kerframe_design::icons::Icon;
use std::sync::Arc;

use iced::widget::{button, container, pick_list, row, space, text, text_input};
use iced::{Alignment, Element, Fill, Length};
use kerframe_core::Rgba;

use super::ColorPickerEvent;
use super::color_picker::to_design_rgba;
use super::scrub::ScrubField;
use super::{
    field_input_id, format_field_value,
    model::{HexColorTarget, InspectorField},
};
use crate::protocol::Message;
use kerframe_design::fonts;
use kerframe_design::style;
use kerframe_design::widgets::color_picker::color_field_row;
use kerframe_design::widgets::wheel::WheelPickList;

pub(crate) fn section<'a>(
    host: &'a impl InspectorHost,
    id: &'static str,
    title: &'static str,
    body: Vec<Element<'a, Message>>,
) -> Element<'a, Message> {
    let s = host.insp_tokens().ui_scale;
    let collapsed = host.insp_inspector().collapsed(id);
    let marker = Icon::disclosure(collapsed);
    let header = button(
        container(
            row![
                marker
                    .view(13. * s)
                    .color(host.insp_tokens().ui.text_muted.to_iced()),
                text(title)
                    .size(style::FONT_CONTROL * s)
                    .font(fonts::GEIST)
                    .color(host.insp_tokens().ui.text_secondary.to_iced()),
            ]
            .spacing(4. * s)
            .align_y(Alignment::Center),
        )
        .width(Fill)
        .align_y(Alignment::Center),
    )
    .width(Fill)
    .height(Length::Fixed(22. * s))
    .padding([0., 2. * s])
    .on_press(Message::InspectorToggleSection(id.into()))
    .style(move |_, status| style::button_ghost(host.insp_tokens(), status));
    if collapsed {
        return header.into();
    }
    let mut column = iced::widget::column![header].spacing(3. * s);
    for item in body {
        column = column.push(item);
    }
    column.width(Fill).into()
}
pub(crate) fn scrub_row<'a>(
    host: &'a impl InspectorHost,
    label: impl Into<String>,
    field: InspectorField,
    step: f32,
) -> Element<'a, Message> {
    let s = host.insp_tokens().ui_scale;
    let label = label.into();
    let project = host.insp_snapshot().project();
    let Some(value) = field.read(project) else {
        return row![
            text(label)
                .size(12. * s)
                .width(Length::Fixed(84. * s))
                .wrapping(text::Wrapping::None)
                .color(host.insp_tokens().ui.text_muted.to_iced()),
            space().width(Length::Fixed(16. * s)),
            text("—")
                .size(style::FONT_HUD * s)
                .font(fonts::GEIST_MONO)
                .color(host.insp_tokens().ui.text_muted.to_iced()),
        ]
        .spacing(4. * s)
        .align_y(Alignment::Center)
        .height(Length::Fixed(style::CONTROL_HEIGHT * s))
        .into();
    };
    let key = field.key();
    let editing = host.insp_inspector().is_editing(&key);
    let draft = host
        .insp_inspector()
        .draft(&key)
        .map(str::to_owned)
        .unwrap_or_else(|| format_field_value(&field, value));
    let input_field = field.clone();
    let submit_field = field.clone();
    let tokens = host.insp_tokens().clone();
    let input = text_input("", &draft)
        .id(field_input_id(&field))
        .size(style::FONT_HUD * s)
        .padding([2. * s, 5. * s])
        .on_input(move |text| Message::InspectorText {
            field: input_field.clone(),
            text,
        })
        .on_submit(Message::InspectorSubmitText(submit_field))
        .style(move |_, status| {
            style::input_numeric(
                &tokens,
                matches!(status, text_input::Status::Focused { .. }),
            )
        })
        .into();
    let reset = field.reset_value_in(project);
    let modified = field.modified_in(project, value);
    let reset_field = field.clone();
    let reset_slot: Element<'a, Message> = if modified {
        button(
            container(
                Icon::RotateCcw
                    .view(13. * s)
                    .color(host.insp_tokens().ui.text_secondary.to_iced()),
            )
            .center(Fill),
        )
        .width(Length::Fixed(16. * s))
        .height(Length::Fixed(16. * s))
        .padding(0)
        .on_press(Message::InspectorCommit {
            field: reset_field,
            value: reset,
            gesture: false,
        })
        .style(move |_, status| style::button_ghost(host.insp_tokens(), status))
        .into()
    } else {
        space().width(Length::Fixed(16. * s)).into()
    };
    let suffix = field.suffix();
    let scrub = Element::new(ScrubField {
        tokens: host.insp_tokens().clone(),
        field,
        value,
        suffix,
        step_per_pixel: step,
        editing,
        snapshot: Arc::clone(host.insp_snapshot()),
        controller: Arc::clone(host.insp_preview_controller()),
        input,
    });
    row![
        text(label)
            .size(12. * s)
            .width(Length::Fixed(84. * s))
            .wrapping(text::Wrapping::None)
            .color(host.insp_tokens().ui.text_secondary.to_iced()),
        reset_slot,
        container(scrub).width(Fill),
    ]
    .spacing(4. * s)
    .align_y(Alignment::Center)
    .height(Length::Fixed(style::CONTROL_HEIGHT * s))
    .into()
}
pub(crate) fn selector_row<'a>(
    host: &'a impl InspectorHost,
    label: &'a str,
    control: Element<'a, Message>,
) -> Element<'a, Message> {
    let s = host.insp_tokens().ui_scale;
    row![
        text(label)
            .size(12. * s)
            .width(Length::Fixed(84. * s))
            .wrapping(text::Wrapping::None)
            .color(host.insp_tokens().ui.text_secondary.to_iced()),
        space().width(Length::Fixed(16. * s)),
        container(control).width(Fill),
    ]
    .spacing(4. * s)
    .align_y(Alignment::Center)
    .height(Length::Fixed(style::CONTROL_HEIGHT * s))
    .into()
}
pub(crate) fn wheel_pick<'a>(
    control: Element<'a, Message>,
    step: Box<dyn Fn(bool) -> Option<Message> + 'a>,
) -> Element<'a, Message> {
    Element::new(WheelPickList {
        content: control,
        step,
    })
}
pub(crate) fn pick_list_control<'a>(
    host: &impl InspectorHost,
    options: Vec<String>,
    selected: Option<String>,
    on_select: impl Fn(String) -> Message + 'a,
) -> Element<'a, Message> {
    let s = host.insp_tokens().ui_scale;
    let tokens = host.insp_tokens().clone();
    pick_list(options, selected, on_select)
        .handle(Icon::pick_handle(13. * s))
        .text_size(style::FONT_HUD * s)
        .padding([2. * s, 4. * s])
        .width(Fill)
        .style(move |_, status| {
            style::pick_list_style(&tokens, !matches!(status, pick_list::Status::Active))
        })
        .into()
}
pub(crate) fn info_row<'a>(
    host: &'a impl InspectorHost,
    key: impl Into<String>,
    value: impl Into<String>,
    tone: Option<iced::Color>,
) -> Element<'a, Message> {
    let s = host.insp_tokens().ui_scale;
    row![
        text(key.into())
            .size(style::FONT_HUD * s)
            .width(Length::Fixed(84. * s))
            .wrapping(text::Wrapping::None)
            .color(host.insp_tokens().ui.text_muted.to_iced()),
        text(value.into())
            .width(Fill)
            .size(style::FONT_HUD * s)
            .font(fonts::GEIST_MONO)
            .wrapping(text::Wrapping::WordOrGlyph)
            .color(tone.unwrap_or_else(|| host.insp_tokens().ui.text_primary.to_iced())),
    ]
    .spacing(4. * s)
    .align_y(Alignment::Center)
    .padding([2. * s, 0.])
    .into()
}
pub(crate) fn hex_color_row<'a>(
    host: &'a impl InspectorHost,
    label: &'a str,
    target: HexColorTarget,
    color: Rgba,
) -> Element<'a, Message> {
    let key = target.key();
    let draft = host.insp_inspector().draft(&key).map(str::to_owned);
    let open = host.insp_color_picker().is_open_for(&target);
    let on_event: Arc<dyn Fn(ColorPickerEvent) -> Message + Send + Sync> =
        Arc::new(Message::ColorPicker);
    color_field_row(
        host.insp_tokens(),
        label,
        target,
        to_design_rgba(color),
        draft.as_deref(),
        open,
        &on_event,
    )
}

pub(crate) fn segmented_row<'a>(
    host: &impl InspectorHost,
    items: Vec<Element<'a, Message>>,
) -> Element<'a, Message> {
    let mut row = row![]
        .spacing(2. * host.insp_tokens().ui_scale)
        .align_y(Alignment::Center);
    for item in items {
        row = row.push(item);
    }
    row.into()
}

pub(crate) fn inspector_empty_state<'a>(
    host: &'a impl InspectorHost,
    message: &'a str,
) -> Element<'a, Message> {
    let s = host.insp_tokens().ui_scale;
    container(
        text(message)
            .size(style::FONT_CONTROL * s)
            .color(host.insp_tokens().ui.text_secondary.to_iced()),
    )
    .padding(8. * s)
    .width(Fill)
    .into()
}

fn cycle_index(len: usize, current: usize, forward: bool) -> Option<usize> {
    if len <= 1 {
        return None;
    }
    Some(if forward {
        (current + 1) % len
    } else {
        (current + len - 1) % len
    })
}
