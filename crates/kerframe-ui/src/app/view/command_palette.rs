use crate::app::App;
use crate::modals::command_palette::{Entry, Event, INPUT, LIST, M, ROW, input::QueryInput};
use crate::modals::settings::tabs::keymaps;
use kerframe_design::icons::Icon;

use iced::{
    Alignment, Element, Fill, Font,
    widget::{
        button, column, container, mouse_area, opaque, rich_text, row, scrollable, space, span,
        stack, text, text_input,
    },
};
use kerframe_design::{fonts, style};

impl App {
    pub(crate) fn palette_view(&self) -> Element<'_, M> {
        let t = &self.tokens;
        let s = self.palette_scale();
        let state = &self.palette;
        let width = (self.viewport_size.width * 0.48)
            .clamp(480. * s, 680. * s)
            .min(self.viewport_size.width - 12.)
            .max(1.);
        let input = text_input("Execute a command…", &state.query)
            .id(INPUT)
            .padding([10. * s, 14. * s])
            .size(14. * s)
            .on_input(|q| M::Palette(Event::Query(q)))
            .style(move |_, _| {
                let mut b = style::input_numeric(t, false);
                b.border = Default::default();
                b.background = t.ui.bg_panel.to_iced().into();
                b
            });
        let rule = || {
            container(space())
                .height(t.metrics.border_width)
                .width(Fill)
                .style(move |_| container::Style {
                    background: Some(t.ui.border_subtle.to_iced().into()),
                    ..Default::default()
                })
        };
        let rows = state
            .results
            .iter()
            .enumerate()
            .fold(column![], |list, (i, e)| list.push(self.palette_row(i, e)));
        let height = self
            .list_height()
            .min(state.results.len().max(1) as f32 * ROW * s);
        let body: Element<'_, M> = if state.results.is_empty() {
            container(
                text("No matching commands")
                    .size(12. * s)
                    .color(t.ui.text_secondary.to_iced()),
            )
            .height(ROW * s)
            .padding([0., 14. * s])
            .align_y(Alignment::Center)
            .into()
        } else {
            scrollable(rows)
                .id(LIST)
                .height(height)
                .width(Fill)
                .direction(scrollable::Direction::Vertical(
                    scrollable::Scrollbar::new()
                        .width(5. * s)
                        .scroller_width(5. * s)
                        .margin(1. * s),
                ))
                .style(move |theme, status| style::thin_scrollbar(t, theme, status))
                .on_scroll(|v| M::Palette(Event::Scroll(v.absolute_offset().y)))
                .into()
        };
        let card = container(column![
            Element::new(QueryInput {
                content: input.into()
            }),
            rule(),
            container(body).padding([4. * s, 5. * s]),
            rule(),
            self.palette_footer()
        ])
        .width(width)
        .clip(true)
        .padding(t.metrics.border_width)
        .style(move |_| style::modal_card(t));
        let backdrop = container(
            mouse_area(space().width(Fill).height(Fill)).on_press(M::Palette(Event::Close)),
        )
        .style(move |_| container::Style {
            background: Some(t.ui.palette_backdrop.to_iced().into()),
            ..Default::default()
        });
        stack![
            opaque(backdrop),
            container(opaque(card))
                .center_x(Fill)
                .padding(iced::Padding::default().top(52. * s))
        ]
        .width(Fill)
        .height(Fill)
        .into()
    }
    fn palette_row<'a>(&'a self, i: usize, e: &'a Entry) -> Element<'a, M> {
        let t = &self.tokens;
        let s = self.palette_scale();
        let c = &self.palette.commands[e.index];
        let selected = i == self.palette.selected;
        let disabled = c.reason.is_some();
        let prefix = c
            .label
            .split_once(": ")
            .map_or(0, |(p, _)| p.chars().count() + 2);
        let mut spans = Vec::new();
        let mut start = 0;
        let mut previous = None;
        for (n, (pos, _)) in c
            .label
            .char_indices()
            .chain(std::iter::once((c.label.len(), ' ')))
            .enumerate()
        {
            let current = (e.hit.indices.binary_search(&n).is_ok(), n < prefix);
            if previous != Some(current) || pos == c.label.len() {
                if let Some((matched, ns)) = previous {
                    let color = if matched {
                        t.ui.match_highlight
                    } else if disabled {
                        t.ui.text_muted
                    } else if ns {
                        t.ui.text_secondary
                    } else {
                        t.ui.text_primary
                    };
                    let mut part = span::<(), _>(&c.label[start..pos]).color(color.to_iced());
                    if matched {
                        part = part.font(Font {
                            weight: iced::font::Weight::Semibold,
                            ..fonts::GEIST
                        })
                    }
                    spans.push(part);
                }
                previous = Some(current);
                start = pos;
            }
        }
        let label = rich_text(spans)
            .size(13. * s)
            .wrapping(text::Wrapping::None);
        let mut line = row![container(label).clip(true).width(Fill)]
            .spacing(10. * s)
            .height(Fill)
            .align_y(Alignment::Center);
        if let Some(chord) = c
            .binding
            .and_then(|id| keymaps::effective_chord(&self.settings, id))
        {
            line = line.push(
                text(chord)
                    .font(fonts::GEIST_MONO)
                    .size(11. * s)
                    .color(t.ui.text_secondary.to_iced()),
            );
        }
        if e.recent {
            line = line.push(
                Icon::RotateCcw
                    .view(13. * s)
                    .color(t.ui.text_muted.to_iced()),
            )
        }
        button(line)
            .width(Fill)
            .height(ROW * s)
            .padding([0., 10. * s])
            .on_press_maybe((!disabled).then(|| M::Palette(Event::Click(c.id.clone()))))
            .style(move |_, st| {
                let mut b = style::button_ghost(t, st);
                if selected {
                    b.background = Some(t.ui.bg_hover.to_iced().into());
                }
                b.border.radius = t.metrics.radius_sm.into();
                b
            })
            .into()
    }
    fn palette_footer(&self) -> Element<'_, M> {
        let s = self.palette_scale();
        let t = &self.tokens;
        let c = self.palette.current();
        let count = self.palette.results.len();
        let status = c.and_then(|c| c.reason).map_or_else(
            || format!("{count} command{}", if count == 1 { "" } else { "s" }),
            str::to_owned,
        );
        let control = |label: &'static str, hint: &'static str, event: Option<Event>| {
            button(
                row![
                    text(label).size(11. * s),
                    text(hint)
                        .font(fonts::GEIST_MONO)
                        .size(10. * s)
                        .color(t.ui.text_secondary.to_iced())
                ]
                .spacing(6. * s)
                .align_y(Alignment::Center),
            )
            .padding([3. * s, 5. * s])
            .on_press_maybe(event.map(M::Palette))
            .style(move |_, st| style::button_ghost(t, st))
        };
        let mut bar = row![
            text(status)
                .size(11. * s)
                .color(t.ui.text_secondary.to_iced())
                .width(Fill)
        ]
        .align_y(Alignment::Center)
        .spacing(6. * s)
        .height(28. * s)
        .padding([0., 10. * s]);
        if let Some(id) = c.and_then(|c| c.binding) {
            let assigned = keymaps::effective_chord(&self.settings, id).is_some();
            bar = bar.push(control(
                if assigned {
                    "Change Keybinding…"
                } else {
                    "Add Keybinding…"
                },
                "Ctrl+Enter",
                Some(Event::Rebind),
            ));
        }
        bar.push(control(
            "Run",
            "Enter",
            c.filter(|c| c.reason.is_none()).map(|_| Event::Run),
        ))
        .into()
    }
}

impl App {
    pub(crate) fn palette_scale(&self) -> f32 {
        self.tokens.ui_scale.min(
            (self.viewport_size.width / 520.)
                .min(self.viewport_size.height / 170.)
                .max(0.65),
        )
    }

    pub(crate) fn list_height(&self) -> f32 {
        let s = self.palette_scale();
        (360. * s).min((self.viewport_size.height - 140. * s).max(ROW * s))
    }
}
