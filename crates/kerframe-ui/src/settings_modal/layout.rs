use super::{
    SettingsMessage as M, SettingsModalState as State, SettingsTab as Tab, tabs,
    widgets::{View, action, divider},
};
use iced::{
    Alignment, Fill, Font,
    widget::{button, column, container, row, scrollable, space, text, text_input},
};
use kerframe_design::{fonts, style, theme::ThemeTokens as Theme};

pub const SIDEBAR_WIDTH: f32 = 230.;
pub const SEARCH: &str = "settings-search";
pub const BODY: &str = "settings-body";
#[must_use]
pub fn modal_dimensions(window: iced::Size) -> iced::Size {
    iced::Size::new(
        (window.width * 0.82).clamp(920., 1320.).min(window.width),
        (window.height * 0.84).clamp(620., 860.).min(window.height),
    )
}
fn scroll<'a>(t: &'a Theme, body: impl Into<View<'a>>) -> iced::widget::Scrollable<'a, M> {
    let s = t.ui_scale;
    scrollable(body)
        .height(Fill)
        .direction(scrollable::Direction::Vertical(
            scrollable::Scrollbar::new()
                .width(6. * s)
                .scroller_width(6. * s)
                .margin(2. * s),
        ))
        .style(move |theme, status| style::thin_scrollbar(t, theme, status))
}
fn sidebar_search<'a>(a: &'a State, t: &'a Theme) -> View<'a> {
    let s = t.ui_scale;
    let search = text_input("Search settings…", &a.query)
        .id(SEARCH)
        .on_input(M::Search)
        .size(12. * s)
        .padding(iced::Padding::from([7. * s, 8. * s]).left(28. * s))
        .style(move |_, status| {
            style::input_numeric(t, matches!(status, text_input::Status::Focused { .. }))
        });
    let search = iced::widget::stack![
        search,
        container(
            iced::widget::canvas(SearchIcon(t))
                .width(14. * s)
                .height(14. * s)
        )
        .padding(8. * s)
    ];
    let mut tools = row![search].align_y(Alignment::Center);
    if !a.query.is_empty() {
        tools = tools.push(action(t, "×", Some(M::Search(String::new())), true));
    }
    container(tools).padding(12. * t.ui_scale).into()
}

fn sidebar<'a>(a: &'a State, t: &'a Theme, counts: [usize; 11]) -> View<'a> {
    let s = t.ui_scale;
    let mut list = column![].spacing(2. * s);
    let mut group = None;
    let searching = !a.query.trim().is_empty();
    if searching && counts.iter().all(|n| *n == 0) {
        list = list.push(
            container(
                text("No matching sections")
                    .size(12. * s)
                    .color(t.ui.text_secondary.to_iced()),
            )
            .padding(10. * s),
        );
    }
    for tab in Tab::ALL {
        group = match tab {
            Tab::General => Some("APPLICATION"),
            Tab::GpuRender => Some("ENGINE & MEDIA"),
            Tab::Export => Some("WORKFLOW & SYSTEM"),
            _ => group,
        };
        let count = counts[tab as usize];
        if searching && count == 0 {
            continue;
        }
        if let Some(name) = group.take() {
            list = list.push(
                container(text(name).size(10. * s).color(t.ui.text_muted.to_iced()))
                    .padding(iced::Padding::from([5. * s, 10. * s]).top(12. * s)),
            );
        }
        let active = a.query.trim().is_empty() && a.tab == tab;
        let stripe = container(space())
            .height(16. * s)
            .width(2. * s)
            .style(move |_| container::Style {
                background: active.then(|| t.ui.accent.to_iced().into()),
                ..Default::default()
            });
        list = list.push(
            button(
                row![stripe, text(tab.label()).size(13. * s).width(Fill)]
                    .extend(searching.then(|| {
                        container(
                            text(count)
                                .size(11. * s)
                                .color(t.ui.text_secondary.to_iced()),
                        )
                        .padding([0., 8. * s])
                        .into()
                    }))
                    .align_y(Alignment::Center)
                    .height(Fill)
                    .spacing(9. * s),
            )
            .padding(0)
            .height(32. * s)
            .width(Fill)
            .on_press(M::SelectTab(tab))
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
    column![
        sidebar_search(a, t),
        scroll(t, container(list).padding([0., 10. * s])),
        divider(t, false),
        container(
            text(if cfg!(target_os = "macos") {
                "Esc  Close    ·    Cmd+F  Search"
            } else {
                "Esc  Close    ·    Ctrl+F  Search"
            })
            .size(11. * s)
            .color(t.ui.text_muted.to_iced())
        )
        .padding(14. * s)
    ]
    .width(SIDEBAR_WIDTH * s)
    .height(Fill)
    .into()
}
pub fn modal_shell<'a>(a: &'a State, t: &'a Theme, window: iced::Size) -> View<'a> {
    let size = modal_dimensions(window);
    let s = t.ui_scale;
    let compact = size.width / s < 780.;
    let (rows, counts, modified) = tabs::build(a, t, compact);
    let count: usize = counts.iter().sum();
    let search = !a.query.trim().is_empty();
    let title = if search {
        format!("Search Results ({count})")
    } else {
        a.tab.label().to_owned()
    };
    let header = row![
        text(title)
            .size(15. * s)
            .font(Font {
                weight: iced::font::Weight::Semibold,
                ..fonts::GEIST
            })
            .width(Fill),
        action(
            t,
            if compact {
                "JSON"
            } else {
                "Open settings.json"
            },
            Some(M::OpenFile),
            true
        ),
        action(
            t,
            if compact { "Reset" } else { "Reset Section" },
            (modified && !search).then_some(M::ResetTab),
            false
        ),
        button(container(text("×").size(18. * s)).center(Fill))
            .width(28. * s)
            .height(28. * s)
            .padding(0)
            .on_press(M::Close)
            .style(move |_, status| style::button_ghost(t, status))
    ]
    .spacing(8. * s)
    .padding([0., 24. * s])
    .height(48. * s)
    .align_y(Alignment::Center);
    let mut right = column![header, divider(t, false)];
    if !a.restart_reasons().is_empty() {
        right = right.push(
            row![
                text("Restart Kerframe to apply new GPU device settings.")
                    .size(12. * s)
                    .color(t.ui.warning.to_iced())
                    .width(Fill),
                action(t, "Revert", Some(M::RevertGpu), true)
            ]
            .align_y(Alignment::Center)
            .padding([4. * s, 24. * s]),
        );
    }
    if let Some(status) = a.copied_at.map(|_| "Copied").or(a.status.as_deref()) {
        right = right.push(
            container(
                text(status)
                    .size(12. * s)
                    .color(t.ui.text_secondary.to_iced()),
            )
            .padding([6. * s, 24. * s]),
        );
    }
    // PickList owns its open state. Recreate only the controls on Escape so the scroll offset survives.
    let controls: View<'_> = if a.menu_epoch.is_multiple_of(2) {
        rows.into()
    } else {
        row![rows].into()
    };
    let body = container(controls)
        .width(Fill)
        .padding(iced::Padding::new(24. * s).top(16. * s));
    let content = scroll(t, body).id(BODY);
    let panel = container(right.push(content))
        .width(Fill)
        .height(Fill)
        .style(|_| container::Style {
            background: Some(t.ui.bg_base.to_iced().into()),
            ..Default::default()
        });
    container(row![sidebar(a, t, counts), divider(t, true), panel])
        .padding(t.metrics.border_width)
        .width(size.width)
        .height(size.height)
        .clip(true)
        .style(|_| style::modal_card(t))
        .into()
}

struct SearchIcon<'a>(&'a Theme);
impl iced::widget::canvas::Program<M> for SearchIcon<'_> {
    type State = ();
    fn draw(
        &self,
        _: &(),
        renderer: &iced::Renderer,
        _: &iced::Theme,
        bounds: iced::Rectangle,
        _: iced::mouse::Cursor,
    ) -> Vec<iced::widget::canvas::Geometry> {
        use iced::widget::canvas;
        let mut frame = canvas::Frame::new(renderer, bounds.size());
        let s = self.0.ui_scale;
        let stroke = canvas::Stroke::default()
            .with_width(1.4 * s)
            .with_color(self.0.ui.text_secondary.to_iced());
        frame.stroke(
            &canvas::Path::circle(iced::Point::new(5.8 * s, 5.8 * s), 4.4 * s),
            stroke,
        );
        frame.stroke(
            &canvas::Path::line(
                iced::Point::new(9. * s, 9. * s),
                iced::Point::new(13. * s, 13. * s),
            ),
            stroke,
        );
        vec![frame.into_geometry()]
    }
}
