//! Session-local command search and dispatch through the editor's existing messages.
mod catalog;
mod fuzzy;
pub mod input;
mod view;
use crate::app::{App, AspectPreset, Message as M, PanelKind};
use crate::modals::settings::SettingsMessage as S;
use crate::modals::settings::{SettingsField, SettingsTab as Tab, tabs::keymaps};
use iced::{
    Task,
    widget::{operation, scrollable},
};
use std::collections::VecDeque;
const INPUT: &str = "command-query";
const LIST: &str = "command-results";
const ROW: f32 = 30.;
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    Toggle,
    Close,
    Query(String),
    Move(i32),
    Edge(bool),
    Scroll(f32),
    Run,
    Click(String),
    Rebind,
}
enum Run {
    Dispatch(Box<M>),
    Tab(Tab),
    Zoom(bool),
    Aspect(AspectPreset),
    Summary,
    SelectAll,
    Probe,
}
pub(crate) struct Command {
    id: String,
    label: String,
    keywords: &'static str,
    binding: Option<&'static str>,
    reason: Option<&'static str>,
    action: Run,
}
struct Entry {
    index: usize,
    hit: fuzzy::Hit,
    recent: bool,
}
#[derive(Default)]
pub(crate) struct State {
    pub(crate) open: bool,
    query: String,
    selected: usize,
    offset: f32,
    mru: VecDeque<String>,
    commands: Vec<Command>,
    results: Vec<Entry>,
}
impl State {
    fn filter(&mut self) {
        let empty = self.query.trim().is_empty();
        let mut matches = Vec::new();
        for (index, c) in self.commands.iter().enumerate() {
            if let Some(hit) = fuzzy::find(&self.query, &c.label, c.keywords) {
                let rank = self
                    .mru
                    .iter()
                    .take(10)
                    .position(|id| *id == c.id)
                    .map_or(0, |i| 10 - i as i32);
                let penalty = if !empty && c.reason.is_some() { 28 } else { 0 };
                let score = hit.score + rank - penalty;
                matches.push((
                    (empty && rank == 0 && c.reason.is_some(), hit.alias, -score),
                    Entry {
                        index,
                        hit,
                        recent: rank > 0,
                    },
                ));
            }
        }
        matches.sort_by_key(|e| e.0);
        self.results = matches.into_iter().map(|(_, e)| e).collect();
        self.selected = 0;
        self.offset = 0.;
    }
    fn current(&self) -> Option<&Command> {
        self.results
            .get(self.selected)
            .map(|e| &self.commands[e.index])
    }
    pub(crate) fn close(&mut self) {
        *self = Self {
            mru: std::mem::take(&mut self.mru),
            ..Self::default()
        };
    }
}
pub(crate) fn key(event: iced::Event, toggle: &str) -> Option<Event> {
    use iced::keyboard::{Event::KeyPressed, Key, key::Named};
    // Resolve the toggle before navigation, even if it is rebound to Ctrl+P.
    let mut chord = event.clone();
    if let iced::Event::Keyboard(KeyPressed { repeat, .. }) = &mut chord {
        *repeat = false;
    }
    let closing = matches!(crate::modals::settings::key_event(chord,false),Some(S::Record(c)) if c.eq_ignore_ascii_case(toggle));
    let iced::Event::Keyboard(KeyPressed {
        key,
        physical_key,
        modifiers,
        repeat,
        ..
    }) = event
    else {
        return None;
    };
    if closing {
        return (!repeat).then_some(Event::Close);
    }
    Some(match key {
        Key::Named(Named::Escape) => Event::Close,
        Key::Named(Named::ArrowDown) => Event::Move(1),
        Key::Named(Named::ArrowUp) => Event::Move(-1),
        Key::Named(Named::PageDown) => Event::Move(9),
        Key::Named(Named::PageUp) => Event::Move(-9),
        Key::Named(Named::Home | Named::End) => Event::Edge(matches!(key, Key::Named(Named::End))),
        Key::Named(Named::Enter) if !repeat => {
            if modifiers.command() || modifiers.control() {
                Event::Rebind
            } else {
                Event::Run
            }
        }
        Key::Character(c) if modifiers.control() && c.eq_ignore_ascii_case("n") => Event::Move(1),
        Key::Character(c) if modifiers.control() && c.eq_ignore_ascii_case("p") => Event::Move(-1),
        _ if modifiers.control() => match physical_key {
            iced::keyboard::key::Physical::Code(iced::keyboard::key::Code::KeyN) => Event::Move(1),
            iced::keyboard::key::Physical::Code(iced::keyboard::key::Code::KeyP) => Event::Move(-1),
            _ => return None,
        },
        _ => return None,
    })
}
impl App {
    fn palette_scale(&self) -> f32 {
        self.tokens.ui_scale.min(
            (self.viewport_size.width / 520.)
                .min(self.viewport_size.height / 170.)
                .max(0.65),
        )
    }
    fn list_height(&self) -> f32 {
        let s = self.palette_scale();
        (360. * s).min((self.viewport_size.height - 140. * s).max(ROW * s))
    }
    pub(crate) fn palette_event(
        &mut self,
        event: Event,
        dispatch: fn(&mut Self, M) -> Task<M>,
    ) -> Task<M> {
        let s = self.palette_scale();
        let height = self.list_height();
        if event == Event::Toggle && !self.palette.open {
            if self.edit_input_blocked() {
                return Task::none();
            }
            self.dismiss_top_menu();
            self.browser.set_options_closed();
            self.menu = None;
            self.panel_menu = None;
            self.media_menu = None;
            self.gap_menu = None;
            self.marker_menu = None;
            self.palette.close();
            self.palette.commands = self.palette_commands();
            self.palette.filter();
            self.palette.open = true;
            return operation::focus(INPUT);
        }
        let state = &mut self.palette;
        if !state.open {
            return Task::none();
        }
        let len = state.results.len();
        match event {
            Event::Toggle | Event::Close => {
                state.close();
                return Task::none();
            }
            Event::Query(query) => {
                state.query = query;
                state.filter();
            }
            Event::Scroll(y) => {
                state.offset = y;
                return Task::none();
            }
            Event::Move(delta) if len > 0 => {
                state.selected = if delta.unsigned_abs() == 1 {
                    (state.selected as i64 + i64::from(delta)).rem_euclid(len as i64) as usize
                } else {
                    state
                        .selected
                        .saturating_add_signed(delta as isize)
                        .min(len - 1)
                };
            }
            Event::Edge(end) if state.query.is_empty() => {
                state.selected = if end { len.saturating_sub(1) } else { 0 }
            }
            Event::Rebind => {
                let Some(action) = state.current().and_then(|c| c.binding) else {
                    return Task::none();
                };
                state.close();
                return Task::batch([
                    self.palette_tab(Tab::Keymaps, false),
                    self.handle_settings_message(S::TextChanged(
                        SettingsField::KeymapSearch,
                        keymaps::action_label(action),
                    )),
                    self.handle_settings_message(S::EditKeymapAction(action.to_owned())),
                ]);
            }
            Event::Run | Event::Click(_) => {
                let id = match event {
                    Event::Click(id) => id,
                    _ => {
                        let Some(c) = state.current() else {
                            return Task::none();
                        };
                        c.id.clone()
                    }
                };
                let Some(cmd) = self
                    .palette_commands()
                    .into_iter()
                    .find(|c| c.id == id && c.reason.is_none())
                else {
                    return Task::none();
                };
                self.palette.close();
                self.palette.mru.retain(|v| v != &id);
                self.palette.mru.push_front(id);
                self.palette.mru.truncate(32);
                return self.dispatch_palette(cmd.action, dispatch);
            }
            _ => return Task::none(),
        }
        let top = state.selected as f32 * ROW * s;
        state.offset = state.offset.min(top).max(top + ROW * s - height).max(0.);
        operation::scroll_to(
            LIST,
            scrollable::AbsoluteOffset {
                x: 0.,
                y: state.offset,
            },
        )
    }
    fn palette_tab(&mut self, tab: Tab, probe: bool) -> Task<M> {
        let task = self.open_settings_modal(probe);
        if let Some(a) = self.settings_modal.as_mut() {
            a.tab = tab;
        }
        task
    }
    fn dispatch_palette(&mut self, action: Run, dispatch: fn(&mut Self, M) -> Task<M>) -> Task<M> {
        match action {
            Run::Tab(tab) => self.palette_tab(tab, false),
            Run::Probe => self.palette_tab(Tab::Hardware, true),
            Run::Aspect(preset) => Task::batch([
                dispatch(self, M::OpenProjectSettings),
                dispatch(self, M::ProjectSettingsAspect(preset)),
            ]),
            Run::Zoom(native) => {
                if native != self.native_zoom {
                    dispatch(self, M::ToggleZoom)
                } else {
                    Task::none()
                }
            }
            Run::SelectAll => {
                let ids = self
                    .snapshot
                    .project()
                    .timeline
                    .tracks
                    .iter()
                    .flat_map(|t| t.clips.iter().map(|c| c.id.clone()))
                    .collect();
                dispatch(self, M::SelectMany(ids, false))
            }
            Run::Summary => {
                let text = self.diagnostics_summary();
                let summary = self.diagnostics.as_ref().map(|d| d.system_summary);
                Task::future(async move {
                    if let Some(f) = summary {
                        format!(
                            "{text}\n{}",
                            tokio::task::spawn_blocking(f).await.unwrap_or_default()
                        )
                    } else {
                        text
                    }
                })
                .then(|text| {
                    Task::batch([iced::clipboard::write(text), Task::done(M::SummaryCopied)])
                })
            }
            Run::Dispatch(message) => {
                let m = *message;
                let prep = match &m {
                    M::Settings(S::PurgeCache(_)) => self.palette_tab(Tab::CacheStorage, false),
                    M::SetLeftTab(_) if self.layout.left_collapsed => {
                        dispatch(self, M::TogglePanel(PanelKind::Left))
                    }
                    M::SetInspectorTab(_) if self.layout.inspector_collapsed => {
                        dispatch(self, M::TogglePanel(PanelKind::Inspector))
                    }
                    _ => Task::none(),
                };
                Task::batch([prep, dispatch(self, m)])
            }
        }
    }
}

#[cfg(test)]
mod tests;
