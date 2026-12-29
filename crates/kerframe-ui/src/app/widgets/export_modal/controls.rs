use super::ExportModalMessage as M;
use iced::{
    Alignment, Element, Fill, Font,
    widget::{button, container, text},
};
use kerframe_design::{fonts, theme::ThemeTokens as Theme};

pub(super) type View<'a> = Element<'a, M>;

pub(super) fn heading<'a>(t: &Theme, title: &'a str) -> iced::widget::Text<'a> {
    text(title)
        .font(Font {
            weight: iced::font::Weight::Semibold,
            ..fonts::GEIST
        })
        .size(14. * t.ui_scale)
        .color(t.ui.text_primary.to_iced())
}

pub(super) fn action<'a>(
    t: &'a Theme,
    name: &'a str,
    msg: Option<M>,
    paint: fn(&Theme, button::Status) -> button::Style,
) -> iced::widget::Button<'a, M> {
    let s = t.ui_scale;
    button(
        container(text(name).size(12. * s).wrapping(text::Wrapping::None))
            .center_y(Fill)
            .align_x(Alignment::Center),
    )
    .height(28. * s)
    .padding([0., 10. * s])
    .on_press_maybe(msg)
    .style(move |_, status| {
        let mut b = paint(t, status);
        if status == button::Status::Disabled {
            b.text_color = t.ui.text_muted.to_iced();
            b.background = None;
            b.border.color = t.ui.border_subtle.to_iced().scale_alpha(0.5);
        }
        b
    })
}

pub(super) fn fps_label(fps: kerframe_core::Rational) -> String {
    format!("{:.3}", fps.as_f64())
        .trim_end_matches('0')
        .trim_end_matches('.')
        .to_owned()
}
