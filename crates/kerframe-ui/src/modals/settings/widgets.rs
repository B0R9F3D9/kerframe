use super::format_f32;
use super::format_field;
use super::{SettingsField as F, SettingsMessage as M, SettingsModalState as State};
use iced::{
    Alignment, Element, Fill,
    widget::{Column, button, container, pick_list, row, text, text_input},
};
use kerframe_design::icons::Icon;
use kerframe_design::{fonts, style, theme::ThemeTokens as Theme};
pub(crate) type View<'a> = Element<'a, M>;

pub(crate) fn action<'a>(t: &'a Theme, label: &'a str, msg: Option<M>, ghost: bool) -> View<'a> {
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
pub(crate) fn pick<'a, T: ToString + Clone + PartialEq + 'a>(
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
    let content = pick_list(std::rc::Rc::clone(&options), Some(selected), {
        let select = std::rc::Rc::clone(&select);
        move |v| M::Selected(Box::new(select(v)))
    })
    .on_open(M::Dropdown(true))
    .on_close(M::Dropdown(false))
    .handle(Icon::pick_handle(13. * s))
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
    kerframe_design::widgets::wheel::attach_wheel(content, options, index, true, move |v| {
        M::Selected(Box::new(select(v)))
    })
}
pub(crate) fn choices<'a, T: PartialEq + Clone + 'a>(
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
pub(crate) fn segments<'a, T: PartialEq + Copy>(
    t: &'a Theme,
    options: impl IntoIterator<Item = (&'static str, T)>,
    selected: T,
    select: impl Fn(T) -> M,
) -> View<'a> {
    style::segments(
        t,
        options
            .into_iter()
            .map(|(label, value)| (label, value, None)),
        selected,
        select,
    )
}

pub(crate) fn toggle<'a>(t: &'a Theme, value: bool, select: impl Fn(bool) -> M + 'a) -> View<'a> {
    style::toggle(t, value, select)
}

pub(crate) fn input<'a>(a: &'a State, t: &'a Theme, f: F, hint: &str, width: f32) -> View<'a> {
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
    let field = if f == F::McpLoopbackPort {
        field.on_submit(M::CommitMcpPort(a.text(f).to_owned()))
    } else {
        field
    };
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
pub(crate) fn unit<'a>(a: &'a State, t: &'a Theme, f: F, suffix: &'static str) -> View<'a> {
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
pub(crate) fn path<'a>(a: &'a State, t: &'a Theme, f: F, hint: &str, browse: M) -> View<'a> {
    let mut r = row![
        input(a, t, f, hint, 195.),
        action(t, "Browse…", Some(browse), false)
    ]
    .spacing(4. * t.ui_scale);
    if !a.text(f).is_empty() {
        r = r.push(clear_button(t, M::TextChanged(f, String::new())));
    }
    r.into()
}
pub(crate) fn divider(t: &Theme, vertical: bool) -> View<'_> {
    style::divider(t, vertical)
}

pub(crate) fn clear_button(t: &Theme, msg: M) -> View<'_> {
    let s = t.ui_scale;

    button(container(Icon::X.view(14. * s)).center(28. * s))
        .padding(0)
        .on_press(msg)
        .style(move |_, status| style::button_ghost(t, status))
        .into()
}

pub(crate) fn loading(a: &State) -> Icon {
    [Icon::Clock12, Icon::Clock3, Icon::Clock6, Icon::Clock9][a.loading_frame % 4]
}

pub(crate) fn numeric_stepper<'a>(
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
                    format_f32(rounded)
                }
            }
            _ => {
                let memory = matches!(f, F::L1VramLimit | F::L2RamLimit);
                let (min, delta) = if memory { (128, 128) } else { (0, 512) };
                let v = format_field(&a.draft, f)?.parse::<u64>().ok()?;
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
    let key = |icon: Icon, up| {
        button(container(icon.view(14. * s)).center(Fill))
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
        key(Icon::Minus, false),
        field,
        key(Icon::Plus, true),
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

pub(crate) fn busy<'a>(t: &'a Theme, a: &State, label: &str) -> View<'a> {
    let s = t.ui_scale;
    button(
        container(
            row![
                loading(a).view(14. * s),
                text(label.to_owned()).size(12. * s)
            ]
            .align_y(Alignment::Center)
            .spacing(5. * s),
        )
        .center_y(Fill),
    )
    .height(28. * s)
    .padding([0., 10. * s])
    .style(move |_, status| style::button_secondary(t, status))
    .into()
}
