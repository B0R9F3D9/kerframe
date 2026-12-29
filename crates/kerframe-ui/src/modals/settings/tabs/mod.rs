mod appearance;
mod audio;
mod export_mcp_diag;
mod general;
mod hardware;
pub mod keymaps;
mod storage;

use super::{
    SettingsField as F, SettingsMessage as M, SettingsModalState as State, SettingsTab as Tab,
    widgets::{View, action, choices, divider, input, path, pick, segments, toggle, unit},
};
use iced::{
    Alignment, Fill, Font,
    widget::{Column, column, container, row, text, tooltip},
};
use kerframe_core::settings::AppSettings;
use kerframe_design::{fonts, style, theme::ThemeTokens as Theme};

pub(crate) struct Page<'a> {
    a: &'a State,
    t: &'a Theme,
    defaults: AppSettings,
    tab: Tab,
    group: &'static str,
    heading: bool,
    heading_action: Option<View<'a>>,
    query: String,
    body: Column<'a, M>,
    count: usize,
    modified: bool,
    compact: bool,
}
pub(crate) fn build<'a>(
    a: &'a State,
    t: &'a Theme,
    compact: bool,
) -> (Column<'a, M>, [usize; 11], bool) {
    let mut p = Page {
        a,
        t,
        compact,
        defaults: AppSettings::default(),
        tab: a.tab,
        group: "",
        heading: false,
        heading_action: None,
        query: a.query.trim().to_lowercase(),
        body: Column::new().width(Fill),
        count: 0,
        modified: false,
    };
    let mut counts = [0; 11];
    for tab in Tab::ALL {
        if p.query.is_empty() && tab != a.tab {
            continue;
        }
        let before = p.count;
        p.tab = tab;
        match tab {
            Tab::General => general::view(&mut p),
            Tab::Appearance => appearance::view(&mut p),
            Tab::Keymaps => keymaps::view(&mut p),
            Tab::GpuRender => hardware::gpu(&mut p),
            Tab::Hardware => hardware::decode(&mut p),
            Tab::CacheStorage => storage::cache(&mut p),
            Tab::Proxies => storage::proxies(&mut p),
            Tab::Audio => audio::view(&mut p),
            Tab::Export => export_mcp_diag::export(&mut p),
            Tab::Mcp => export_mcp_diag::mcp(&mut p),
            Tab::Diagnostics => export_mcp_diag::diagnostics(&mut p),
        }
        counts[tab as usize] = p.count - before;
    }
    if p.count == 0 {
        p.push(
            text(format!("No settings match “{}”", a.query.trim()))
                .size(13. * t.ui_scale)
                .color(t.ui.text_secondary.to_iced())
                .into(),
        );
        p.push(action(
            t,
            "Clear search",
            Some(M::Search(String::new())),
            false,
        ));
    }
    (p.body, counts, p.modified)
}
impl<'a> Page<'a> {
    fn push(&mut self, el: View<'a>) {
        self.body = std::mem::replace(&mut self.body, Column::new()).push(el);
    }
    fn group(&mut self, label: &'static str) {
        self.heading_action = None;
        self.group = label;
        self.heading = true;
    }
    fn matches(&mut self, title: &str, desc: &str, keywords: &str) -> bool {
        if !self.query.is_empty() {
            let haystack = format!(
                "{} {} {title} {desc} {keywords}",
                self.tab.label(),
                self.group
            )
            .to_lowercase();
            if !self
                .query
                .split_whitespace()
                .all(|word| haystack.contains(word))
            {
                return false;
            }
        }
        let t = self.t;
        let s = t.ui_scale;
        if self.heading {
            let name = if self.query.is_empty() {
                self.group.to_owned()
            } else {
                format!("{}  /  {}", self.tab.label(), self.group)
            };
            let extra = self.heading_action.take();
            self.push(
                container(
                    row![
                        text(name)
                            .width(Fill)
                            .font(Font {
                                weight: iced::font::Weight::Semibold,
                                ..fonts::GEIST
                            })
                            .size(14. * s)
                            .color(t.ui.text_primary.to_iced())
                    ]
                    .extend(extra)
                    .align_y(Alignment::Center),
                )
                .padding(
                    iced::Padding::default()
                        .top(if self.count == 0 { 0. } else { 24. * s })
                        .bottom(4. * s),
                )
                .into(),
            );
            self.heading = false;
        }
        self.count += 1;
        true
    }
    fn row(
        &mut self,
        title: &'static str,
        desc: &str,
        keywords: &str,
        reset: Option<M>,
        control: View<'a>,
    ) {
        self.modified |= reset.is_some();
        if !self.matches(title, desc, keywords) {
            return;
        }
        let t = self.t;
        let s = t.ui_scale;
        let mut label = row![text(title).size(13. * s).color(t.ui.text_primary.to_iced())]
            .height(20. * s)
            .align_y(Alignment::Center)
            .spacing(5. * s);
        if let Some(msg) = reset {
            let b = iced::widget::button(
                container(text("↺").size(14. * s).shaping(text::Shaping::Advanced)).center(Fill),
            )
            .width(18. * s)
            .height(18. * s)
            .padding(0)
            .on_press(msg)
            .style(move |_, status| style::button_ghost(t, status));
            label = label.push(
                tooltip(
                    b,
                    text("Reset to default").size(12. * s),
                    tooltip::Position::Top,
                )
                .style(move |_| style::tooltip_box(t)),
            );
        }
        let mut labels = column![label].width(Fill).spacing(3. * s);
        if !desc.is_empty() {
            labels = labels.push(
                text(desc.to_owned())
                    .size(11.5 * s)
                    .color(t.ui.text_secondary.to_iced()),
            );
        }
        if self.compact {
            self.push(
                column![labels, container(control).align_right(Fill)]
                    .padding([10. * s, 0.])
                    .spacing(8. * s)
                    .into(),
            );
        } else {
            self.push(
                row![labels, control]
                    .spacing(16. * s)
                    .padding([12. * s, 0.])
                    .align_y(Alignment::Center)
                    .into(),
            );
        }
        self.push(divider(t, false));
    }
    fn field(&mut self, title: &'static str, desc: &str, keywords: &str, f: F, control: View<'a>) {
        let reset = super::format_field(&self.defaults, f)
            .filter(|v| {
                self.a.error(f).is_some()
                    || super::format_field(&self.a.draft, f).as_ref() != Some(v)
            })
            .map(|v| M::TextChanged(f, v));
        self.row(title, desc, keywords, reset, control);
    }
    fn note(&mut self, note: &str) {
        self.push(
            text(note.to_owned())
                .size(12. * self.t.ui_scale)
                .color(self.t.ui.text_secondary.to_iced())
                .into(),
        );
    }
}
fn reset<T: PartialEq + Copy>(current: T, default: T, set: impl FnOnce(T) -> M) -> Option<M> {
    if current == default {
        None
    } else {
        Some(set(default))
    }
}
fn rates<'a>(a: &'a State, t: &'a Theme, f: F) -> View<'a> {
    let mut options = vec![
        ("44.1 kHz", "44100"),
        ("48 kHz", "48000"),
        ("96 kHz", "96000"),
    ];
    if f == F::AudioSampleRate {
        options.insert(0, ("Device Default", ""));
    }
    choices(t, options, a.text(f), move |v| {
        M::TextChanged(f, v.to_owned())
    })
}
