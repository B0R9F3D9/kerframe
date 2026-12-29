use crate::app::App;
use crate::modals::command_palette::{Event, INPUT, LIST, ROW, Run};
use crate::modals::settings::{
    SettingsField, SettingsMessage as S, SettingsTab as Tab, tabs::keymaps,
};
use crate::protocol::{Message as M, PanelKind};
use iced::{
    Task,
    widget::{operation, scrollable},
};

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
    pub(crate) fn palette_tab(&mut self, tab: Tab, probe: bool) -> Task<M> {
        let task = self.open_settings_modal(probe);
        if let Some(a) = self.settings_modal.as_mut() {
            a.tab = tab;
        }
        task
    }
    pub(crate) fn dispatch_palette(
        &mut self,
        action: Run,
        dispatch: fn(&mut Self, M) -> Task<M>,
    ) -> Task<M> {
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
