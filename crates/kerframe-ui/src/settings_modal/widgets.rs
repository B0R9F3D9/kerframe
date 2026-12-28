use super::{SettingsField as F, SettingsMessage as M, SettingsModalState as State};
use crate::{fonts, style, theme::ThemeTokens as Theme};
use iced::{
    Alignment, Element, Fill,
    widget::{Column, Row, button, container, pick_list, row, text, text_input, toggler},
};
pub(super) type View<'a> = Element<'a, M>;

pub(super) fn action<'a>(t: &'a Theme, label: &'a str, msg: Option<M>, ghost: bool) -> View<'a> {
    let s = t.ui_scale;
    button(style::button_label(
        label,
        12. * s,
        Some(fonts::GEIST),
        false,
    ))
    .height(28. * s)
    .padding([0., 10. * s])
    .on_press_maybe(msg)
    .style(move |_, status| {
        if ghost {
            style::button_ghost(t, status)
        } else {
            style::button_secondary(t, status)
        }
    })
    .into()
}
pub(super) fn pick<'a, T: ToString + Clone + PartialEq + 'a>(
    t: &'a Theme,
    options: Vec<T>,
    selected: T,
    select: impl Fn(T) -> M + 'a,
    width: f32,
) -> View<'a> {
    let s = t.ui_scale;
    let ui = &t.ui;
    let index = options.iter().position(|v| v == &selected);
    let options: std::rc::Rc<[T]> = options.into();
    let select = std::rc::Rc::new(select);
    let step = {
        let select = std::rc::Rc::clone(&select);
        let options = std::rc::Rc::clone(&options);
        move |next: bool| {
            let i = index?;
            let target = if next {
                i.checked_add(1)?
            } else {
                i.checked_sub(1)?
            };
            options.get(target).cloned().map(|v| select(v))
        }
    };
    let content = pick_list(options, Some(selected), move |v| {
        M::Selected(Box::new(select(v)))
    })
    .on_open(M::Dropdown(true))
    .on_close(M::Dropdown(false))
    .text_size(12. * s)
    .padding([6. * s, 9. * s])
    .width(width * s)
    .style(move |_, status| style::pick_list_style(t, !matches!(status, pick_list::Status::Active)))
    .menu_style(move |_| iced::overlay::menu::Style {
        background: ui.bg_panel.to_iced().into(),
        border: style::pick_list_style(t, false).border,
        text_color: ui.text_primary.to_iced(),
        selected_text_color: ui.text_primary.to_iced(),
        selected_background: ui.bg_hover.to_iced().into(),
        shadow: Default::default(),
    })
    .into();
    Element::new(crate::widgets::wheel::WheelPickList {
        content,
        step: Box::new(step),
    })
}
pub(super) fn choices<'a, T: PartialEq + Clone + 'a>(
    t: &'a Theme,
    options: Vec<(&'static str, T)>,
    selected: T,
    select: impl Fn(T) -> M + 'a,
) -> View<'a> {
    let label = options
        .iter()
        .find(|(_, v)| *v == selected)
        .map_or("Custom", |v| v.0);
    pick(
        t,
        options.iter().map(|v| v.0).collect(),
        label,
        move |name| {
            select(
                options
                    .iter()
                    .find(|v| v.0 == name)
                    .map_or_else(|| selected.clone(), |v| v.1.clone()),
            )
        },
        240.,
    )
}
pub(super) fn segments<'a, T: PartialEq + Copy>(
    t: &'a Theme,
    options: impl IntoIterator<Item = (&'static str, T)>,
    selected: T,
    select: impl Fn(T) -> M,
) -> View<'a> {
    let s = t.ui_scale;
    let mut items = Row::new().spacing(2. * s);
    for (label, v) in options {
        let active = v == selected;
        items = items.push(
            button(style::button_label(
                label,
                12. * s,
                Some(fonts::GEIST),
                false,
            ))
            .height(24. * s)
            .padding([0., 10. * s])
            .on_press(select(v))
            .style(move |_, status| {
                let mut b = style::button_ghost(t, status);
                if active {
                    b.background = Some(t.ui.bg_hover.to_iced().into());
                    b.text_color = t.ui.text_primary.to_iced();
                }
                b
            }),
        );
    }
    container(items)
        .padding(2. * s)
        .style(|_| style::card_surface(t))
        .into()
}
pub(super) fn toggle(t: &Theme, value: bool, select: fn(bool) -> M) -> View<'_> {
    toggler(value)
        .size(18. * t.ui_scale)
        .on_toggle(select)
        .style(move |_, status| {
            let ui = &t.ui;
            let hover = matches!(status, toggler::Status::Hovered { .. });
            toggler::Style {
                background: if value {
                    ui.accent
                } else if hover {
                    ui.border_strong
                } else {
                    ui.bg_hover
                }
                .to_iced()
                .into(),
                background_border_width: if value { 0. } else { t.metrics.border_width },
                background_border_color: ui.border_strong.to_iced(),
                foreground: if value {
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
pub(super) fn input<'a>(a: &'a State, t: &'a Theme, f: F, hint: &str, width: f32) -> View<'a> {
    let s = t.ui_scale;
    let field = text_input(hint, a.text(f))
        .size(12. * s)
        .font(fonts::GEIST_MONO)
        .padding([6. * s, 8. * s])
        .width(width * s)
        .on_input(move |v| M::TextChanged(f, v))
        .style(move |_, status| {
            style::input_numeric(t, matches!(status, text_input::Status::Focused { .. }))
        });
    let mut c = Column::new().push(field).spacing(3. * s);
    if let Some(error) = a.error(f) {
        c = c.push(
            text(error)
                .width(width.max(160.) * s)
                .size(11. * s)
                .color(t.ui.danger.to_iced()),
        );
    }
    c.into()
}
pub(super) fn unit<'a>(a: &'a State, t: &'a Theme, f: F, suffix: &'static str) -> View<'a> {
    row![
        input(a, t, f, "", 88.),
        text(suffix)
            .size(12. * t.ui_scale)
            .color(t.ui.text_secondary.to_iced())
    ]
    .spacing(6. * t.ui_scale)
    .align_y(Alignment::Center)
    .into()
}
pub(super) fn path<'a>(a: &'a State, t: &'a Theme, f: F, hint: &str, browse: M) -> View<'a> {
    let mut r = row![
        input(a, t, f, hint, 195.),
        action(t, "Browse…", Some(browse), false)
    ]
    .spacing(4. * t.ui_scale);
    if !a.text(f).is_empty() {
        r = r.push(action(t, "×", Some(M::TextChanged(f, String::new())), true));
    }
    r.into()
}
pub(super) fn divider(t: &Theme, vertical: bool) -> View<'_> {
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

pub(super) fn loading(a: &State) -> &'static str {
    ["◴", "◷", "◶", "◵"][a.loading_frame % 4]
}
pub(super) fn numeric_stepper<'a>(
    a: &'a State,
    t: &'a Theme,
    f: F,
    unit: &'static str,
) -> View<'a> {
    let s = t.ui_scale;
    let size = style::CONTROL_HEIGHT * s;
    let step = |up| -> Option<M> {
        let value = match f {
            F::UiScale | F::BaseFontSize => {
                let (v, min, max, delta) = if f == F::UiScale {
                    (a.draft.appearance.ui_scale * 100., 50., 400., 10.)
                } else {
                    (a.draft.appearance.base_font_size, 9., 24., 1.)
                };
                let result = (v + if up { delta } else { -delta }).clamp(min, max);
                if (v - result).abs() < f32::EPSILON {
                    return None;
                }
                let rounded = (result * 100.).round() / 100.;
                if f == F::UiScale {
                    rounded.to_string()
                } else {
                    super::format_f32(rounded)
                }
            }
            _ => {
                let memory = matches!(f, F::L1VramLimit | F::L2RamLimit);
                let (min, delta) = if memory { (128, 128) } else { (0, 512) };
                let v = super::format_field(&a.draft, f)?.parse::<u64>().ok()?;
                let result = if up {
                    v.saturating_add(delta)
                } else {
                    v.saturating_sub(delta).max(min).min(v)
                };
                if v == result {
                    return None;
                }
                result.to_string()
            }
        };
        Some(M::TextChanged(f, value))
    };
    let key = |label: &'static str, up| {
        button(container(text(label).size(14. * s).line_height(1.)).center(Fill))
            .width(size)
            .height(size)
            .padding(0)
            .on_press_maybe(step(up))
            .style(move |_, status| style::button_secondary(t, status))
    };
    let field = text_input("", a.text(f))
        .size(12. * s)
        .line_height(1.)
        .padding([6. * s, 5. * s])
        .width(72. * s)
        .font(fonts::GEIST_MONO)
        .align_x(iced::alignment::Horizontal::Center)
        .on_input(move |v| M::TextChanged(f, v))
        .style(move |_, status| {
            style::input_numeric(t, matches!(status, text_input::Status::Focused { .. }))
        });
    let controls = row![
        key("−", false),
        field,
        key("+", true),
        text(unit)
            .size(12. * s)
            .color(t.ui.text_secondary.to_iced())
    ]
    .spacing(4. * s)
    .align_y(Alignment::Center);
    Column::new()
        .push(controls)
        .extend(a.error(f).map(|err| {
            text(err)
                .width(160. * s)
                .size(11. * s)
                .color(t.ui.danger.to_iced())
                .into()
        }))
        .spacing(4. * s)
        .into()
}

pub(super) fn busy<'a>(t: &'a Theme, a: &State, label: &str) -> View<'a> {
    let s = t.ui_scale;
    button(
        container(
            text(format!("{}  {label}", loading(a)))
                .shaping(text::Shaping::Advanced)
                .size(12. * s),
        )
        .center_y(Fill),
    )
    .height(28. * s)
    .padding([0., 10. * s])
    .style(move |_, status| style::button_secondary(t, status))
    .into()
}
