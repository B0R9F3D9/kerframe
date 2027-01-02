//! Session-local command search and dispatch through the editor's existing messages.
use crate::modals::settings::key_event;
mod fuzzy;
pub mod input;
use crate::modals::settings::SettingsMessage as S;
use crate::modals::settings::SettingsTab as Tab;
use crate::protocol::AspectPreset;
pub(crate) use crate::protocol::CommandPaletteEvent as Event;
pub(crate) use crate::protocol::Message as M;
use std::collections::VecDeque;
pub(crate) const INPUT: &str = "command-query";
pub(crate) const LIST: &str = "command-results";
pub(crate) const ROW: f32 = 30.;
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Run {
    Dispatch(Box<M>),
    Tab(Tab),
    Zoom(bool),
    Aspect(AspectPreset),
    Summary,
    SelectAll,
    Probe,
}
pub(crate) struct Command {
    pub(crate) id: String,
    pub(crate) label: String,
    pub(crate) keywords: &'static str,
    pub(crate) binding: Option<&'static str>,
    pub(crate) reason: Option<&'static str>,
    pub(crate) action: Run,
}
pub(crate) struct Entry {
    pub(crate) index: usize,
    pub(crate) hit: fuzzy::Hit,
    pub(crate) recent: bool,
}
#[derive(Default)]
pub(crate) struct State {
    pub(crate) open: bool,
    pub(crate) query: String,
    pub(crate) selected: usize,
    pub(crate) offset: f32,
    pub(crate) mru: VecDeque<String>,
    pub(crate) commands: Vec<Command>,
    pub(crate) results: Vec<Entry>,
}
impl State {
    pub(crate) fn filter(&mut self) {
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
    pub(crate) fn current(&self) -> Option<&Command> {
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
    let closing =
        matches!(key_event(chord,false),Some(S::Record(c)) if c.eq_ignore_ascii_case(toggle));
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
