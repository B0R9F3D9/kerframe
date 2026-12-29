use crate::app::App;
use crate::protocol::{Message, PanelKind};
use crate::ui_layout::{PANEL_HEADER_HEIGHT, UiLayout};
use iced::widget::{button, column, container, space, text};
use iced::{Element, Fill, Length, Size};
use kerframe_design::style::{self, button_ghost};
use kerframe_design::widgets::{controls::FOOTER_HEIGHT, menu};

pub(crate) const FPS: [(&str, u32, u32); 8] = [
    ("23.976", 24000, 1001),
    ("24", 24, 1),
    ("25", 25, 1),
    ("29.97", 30000, 1001),
    ("30", 30, 1),
    ("50", 50, 1),
    ("59.94", 60000, 1001),
    ("60", 60, 1),
];

impl App {
    pub(crate) fn effective_layout(&self, size: Size) -> UiLayout {
        let scale = self.tokens.ui_scale.max(0.01);
        let viewport_width = size.width / scale;
        let viewport_height = size.height / scale;
        let mut layout = self.layout.clone();
        layout.clamp_for_viewport(viewport_width, viewport_height);
        let rows: f32 = self
            .snapshot
            .project()
            .timeline
            .tracks
            .iter()
            .map(|t| self.track_height(&t.id))
            .sum();
        let full = rows + crate::panes::timeline::RULER_HEIGHT + FOOTER_HEIGHT;
        if (0.0..=style::CONTROL_HEIGHT).contains(&(full - layout.timeline_height_px)) {
            layout.timeline_height_px = full;
            layout.clamp_for_viewport(viewport_width, viewport_height);
        }
        if viewport_width < 780. {
            layout.inspector_collapsed = true;
        }
        if viewport_width < 580. {
            layout.left_collapsed = true;
        }
        layout
    }
    pub(crate) fn tab<'a>(
        &'a self,
        label: &'a str,
        active: bool,
        msg: Message,
    ) -> Element<'a, Message> {
        let s = self.tokens.ui_scale;
        let ui = &self.tokens.ui;
        let label = container(
            text(label)
                .wrapping(text::Wrapping::None)
                .size(11. * s)
                .color(
                    if active {
                        ui.text_primary
                    } else {
                        ui.text_muted
                    }
                    .to_iced(),
                ),
        )
        .padding([0., 5. * s])
        .center_y(26. * s);
        let underline = container(space())
            .width(Fill)
            .height(2. * s)
            .style(move |_| container::Style {
                background: active.then(|| ui.text_primary.to_iced().into()),
                ..Default::default()
            });
        button(column![label, underline].width(Length::Shrink))
            .padding(0)
            .on_press(msg)
            .style(|_, st| button_ghost(&self.tokens, st))
            .into()
    }
    pub(crate) fn panel_header<'a>(
        &'a self,
        kind: PanelKind,
        tabs: Element<'a, Message>,
    ) -> Element<'a, Message> {
        let content = container(
            iced::widget::scrollable(tabs)
                .direction(iced::widget::scrollable::Direction::Horizontal(
                    iced::widget::scrollable::Scrollbar::hidden(),
                ))
                .width(Fill),
        )
        .clip(true)
        .width(Fill)
        .height(PANEL_HEADER_HEIGHT * self.tokens.ui_scale)
        .style(|_| container::Style {
            background: Some(self.tokens.ui.bg_surface.to_iced().into()),
            ..Default::default()
        });
        menu::right_click_area(0., content, move |point| Message::PanelMenu(point, kind))
    }
}
