//! Explorer, Media Pool and source-monitor widget rendering.

use crate::app::App;
use crate::commands::Action;
use crate::panes::browser::DropTarget;
use crate::panes::browser::Event;
use crate::panes::browser::Source;
use crate::panes::browser::list;
use crate::panes::browser::list::CardListWidget;
use crate::panes::browser::list::ExplorerListModel;
use crate::panes::browser::list::GUTTER_WIDTH;
use crate::panes::browser::media_panel::{MEDIA_TABLE_COLUMNS, MediaListModel};
use crate::panes::browser::monitor;
#[cfg(test)]
use crate::panes::browser::{SourceButtonsTag, SourceScrubberTag, SourceTimecodeTag, Tagged};
use crate::protocol::MediaMenuTarget;
use crate::protocol::Message;
use crate::protocol::ViewMode;
use iced::widget::column;
use iced::widget::{button, canvas, container, row, space, stack, text, text_input};
use iced::{Alignment, Element, Fill, Length};
use kerframe_core::RippleScope;
use kerframe_design::fonts;
use kerframe_design::icons::Icon;
use kerframe_design::style;
use kerframe_design::style::button_ghost;
use kerframe_design::style::panel_container;
use kerframe_design::widgets::controls::add_button;
use kerframe_design::widgets::elided::ElidedText;
use kerframe_design::widgets::menu::right_click_area;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

const TOOLS_HEIGHT: f32 = 24.;
const PANEL_INSET_X: f32 = 8.;
const PANEL_INSET_Y: f32 = 6.;
const ROW_GAP: f32 = 2.;
const EXPLORER_INLINE_WIDTH: f32 = 260.;

impl App {
    pub(crate) fn source_controls<'a>(&'a self, src: &'a Source) -> Element<'a, Message> {
        if src.still() {
            return self.still_source_controls(src);
        }
        self.moving_source_controls(src)
    }

    fn source_button<'a>(
        &'a self,
        label: &'static str,
        tip: &'static str,
        event: Event,
    ) -> Element<'a, Message> {
        self.icon_tooltip(
            self.compact_button(label, false, Message::Browser(event)),
            tip,
        )
    }

    fn source_scope_button<'a>(&'a self, scope: RippleScope) -> Element<'a, Message> {
        let scope_label = match scope {
            RippleScope::TrackOnly => "Track",
            RippleScope::LinkedTracks => "Linked",
            RippleScope::AllUnlockedTracks => "All",
        };
        self.icon_tooltip(
            self.compact_button(scope_label, false, Message::Browser(Event::Scope)),
            format!("Ripple scope: {scope_label}"),
        )
    }

    fn source_place_buttons<'a>(&'a self) -> (Element<'a, Message>, Element<'a, Message>) {
        (
            self.source_button("Insert", "Insert into timeline", Event::Place(true)),
            self.source_button("Overwrite", "Overwrite on timeline", Event::Place(false)),
        )
    }

    fn still_source_controls<'a>(&'a self, src: &'a Source) -> Element<'a, Message> {
        let s = self.tokens.ui_scale;
        let a = &src.asset;
        let path = list::asset_path(a, self.project_dir.as_deref());
        let ext = path
            .extension()
            .unwrap_or_default()
            .to_string_lossy()
            .to_uppercase();
        let name = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let mut summary = format!("{}×{} | {ext}", a.metadata.width, a.metadata.height);
        if let Some((bytes, mtime)) = self.browser.card_stats(&path) {
            let _ = write!(summary, " | {}", list::file_size(bytes));
            if mtime != 0 {
                let _ = write!(summary, " | {}", list::date(mtime));
            }
        }
        let info = column![
            ElidedText::new(
                name,
                style::FONT_CONTROL * s,
                fonts::GEIST,
                self.tokens.ui.text_primary.to_iced()
            ),
            ElidedText::new(
                summary,
                style::FONT_HUD * s,
                fonts::GEIST_MONO,
                self.tokens.ui.text_secondary.to_iced()
            )
        ]
        .width(Fill);
        let (insert, overwrite) = self.source_place_buttons();
        let tokens = &self.tokens;
        container(
            row![info, self.source_scope_button(src.scope), insert, overwrite]
                .spacing(3. * s)
                .align_y(Alignment::Center),
        )
        .width(Fill)
        .height(Length::Shrink)
        .padding([5.0 * s, 8.0 * s])
        .clip(true)
        .style(move |_| panel_container(tokens))
        .into()
    }

    fn moving_source_controls<'a>(&'a self, src: &'a Source) -> Element<'a, Message> {
        let s = self.tokens.ui_scale;
        let tokens = &self.tokens;
        let scrubber = Element::new(monitor::SourceScrubber::new(
            src,
            &self.tokens,
            &self.transport,
            self.project_dir.as_deref(),
            self.browser.cards_handle(),
        ));
        let timecode = Element::new(monitor::SourceTimecode::new(
            src,
            &self.tokens,
            &self.transport,
        ));
        #[cfg(test)]
        let scrubber: Element<'a, Message> =
            Element::new(Tagged::<SourceScrubberTag>::new(scrubber));
        #[cfg(test)]
        let timecode: Element<'a, Message> =
            Element::new(Tagged::<SourceTimecodeTag>::new(timecode));
        let (insert, overwrite) = self.source_place_buttons();
        let buttons = row![
            self.icon_tooltip(
                self.compact_icon(
                    Icon::StepBack,
                    false,
                    Message::Browser(Event::StepSource(-1))
                ),
                "Previous frame"
            ),
            self.playback_button(),
            self.icon_tooltip(
                self.compact_icon(
                    Icon::StepForward,
                    false,
                    Message::Browser(Event::StepSource(1))
                ),
                "Next frame"
            ),
            self.icon_tooltip(
                self.compact_button("I", false, Message::Action(Action::In)),
                "Set In point (I)"
            ),
            self.icon_tooltip(
                self.compact_button("O", false, Message::Action(Action::Out)),
                "Set Out point (O)"
            ),
            self.source_scope_button(src.scope),
            insert,
            overwrite
        ]
        .spacing(3.0 * s)
        .align_y(Alignment::Center);
        #[cfg(test)]
        let buttons: Element<'a, Message> = Element::new(Tagged::<SourceButtonsTag>::new(buttons));
        container(
            column![scrubber, timecode, buttons]
                .spacing(4.0 * s)
                .width(Fill),
        )
        .width(Fill)
        .height(Length::Shrink)
        .padding([5.0 * s, 8.0 * s])
        .clip(true)
        .style(move |_| panel_container(tokens))
        .into()
    }

    pub(crate) fn density(&self) -> Element<'_, Message> {
        let n = self.layout.grid_columns.clamp(2, 5);
        row![
            self.icon_tooltip(
                self.compact_icon(Icon::Minus, false, Message::Browser(Event::Columns(n - 1))),
                "Fewer columns"
            ),
            text(n.to_string()).size(style::FONT_HUD * self.tokens.ui_scale),
            self.icon_tooltip(
                self.compact_icon(Icon::Plus, false, Message::Browser(Event::Columns(n + 1))),
                "More columns"
            )
        ]
        .align_y(Alignment::Center)
        .into()
    }
    pub(crate) fn list_tools<'a>(
        &'a self,
        query: &'a str,
        explorer_width: Option<f32>,
    ) -> Element<'a, Message> {
        let media = explorer_width.is_none();
        let s = self.tokens.ui_scale;
        let view = if media {
            self.browser.media_mode()
        } else {
            self.browser.explorer_mode()
        };
        let search = self.list_search(query, media);
        let mut tools = row![].spacing(2. * s).align_y(Alignment::Center);
        if !media {
            tools = tools.push(self.list_filter_picker());
        }
        for (glyph, mode, label) in [
            (Icon::List, ViewMode::List, "List view"),
            (Icon::LayoutGrid, ViewMode::Grid, "Grid view"),
            (Icon::Table2, ViewMode::Table, "Table view"),
        ] {
            tools = tools.push(self.list_mode_button(media, view, mode, glyph, label));
        }
        if !media {
            tools = tools.push(self.list_options_button());
        } else if view == ViewMode::Grid {
            tools = tools.push(self.density());
        }
        let tools = tools.height(TOOLS_HEIGHT * s);
        if explorer_width.is_some_and(|width| width < EXPLORER_INLINE_WIDTH) {
            column![
                container(search).width(Fill).height(TOOLS_HEIGHT * s),
                container(tools).align_right(Fill)
            ]
            .spacing(ROW_GAP * s)
            .into()
        } else {
            row![search, tools]
                .align_y(Alignment::Center)
                .spacing(ROW_GAP * s)
                .into()
        }
    }

    fn list_search<'a>(&'a self, query: &'a str, media: bool) -> Element<'a, Message> {
        let s = self.tokens.ui_scale;
        let ui = &self.tokens.ui;
        let edit = move |value| {
            Message::Browser(if media {
                Event::Search(value)
            } else {
                Event::Query(value)
            })
        };
        let input = text_input("Search", query)
            .padding(iced::Padding {
                top: 3. * s,
                bottom: 3. * s,
                left: 5. * s,
                right: if query.is_empty() { 5. * s } else { 22. * s },
            })
            .size(style::FONT_CONTROL * s)
            .on_input(edit)
            .style(move |_, status| {
                let mut field = style::input_text(&self.tokens, false);
                field.border.color = if matches!(
                    status,
                    text_input::Status::Hovered | text_input::Status::Focused { .. }
                ) {
                    ui.border_strong
                } else {
                    ui.border_subtle
                }
                .to_iced();
                field
            });
        let mut search = iced::widget::stack![input].width(Fill);
        if !query.is_empty() {
            search = search.push(
                container(self.icon_tooltip(
                    self.compact_icon(Icon::X, false, edit(String::new())),
                    "Clear search",
                ))
                .align_right(Fill),
            );
        }
        search.into()
    }

    fn list_filter_picker<'a>(&'a self) -> Element<'a, Message> {
        let s = self.tokens.ui_scale;
        let ui = &self.tokens.ui;
        iced::widget::pick_list(
            ["All", "Video", "Audio", "Images", "LUTs", "Subtitles"],
            Some(self.browser.filter_label()),
            |f| Message::Browser(Event::Filter(f)),
        )
        .width(74. * s)
        .padding(3. * s)
        .handle(Icon::pick_handle(13. * s))
        .text_size(style::FONT_HUD * s)
        .style(move |_, status| {
            style::pick_list_style(
                &self.tokens,
                matches!(status, iced::widget::pick_list::Status::Hovered),
            )
        })
        .menu_style(move |_| iced::overlay::menu::Style {
            background: ui.bg_panel.to_iced().into(),
            border: style::pick_list_style(&self.tokens, false).border,
            text_color: ui.text_primary.to_iced(),
            selected_text_color: ui.text_primary.to_iced(),
            selected_background: ui.bg_hover.to_iced().into(),
            shadow: Default::default(),
        })
        .into()
    }

    fn list_mode_button<'a>(
        &'a self,
        media: bool,
        view: ViewMode,
        mode: ViewMode,
        glyph: Icon,
        label: &'a str,
    ) -> Element<'a, Message> {
        let s = self.tokens.ui_scale;
        let active = view == mode;
        let control = button(container(glyph.view(16. * s)).center(22. * s))
            .padding(0)
            .width(22. * s)
            .height(22. * s)
            .on_press(Message::Browser(if media {
                Event::MediaView(mode)
            } else {
                Event::ExplorerView(mode)
            }))
            .style(move |_, status| style::button_segment(&self.tokens, active, status));
        self.icon_tooltip(control, label)
    }

    fn list_options_button<'a>(&'a self) -> Element<'a, Message> {
        let s = self.tokens.ui_scale;
        let options = button(container(Icon::Ellipsis.view(16. * s)).center(22. * s))
            .padding(0)
            .on_press(Message::Browser(Event::Options))
            .style(move |_, status| {
                style::button_segment(&self.tokens, self.browser.options_open(), status)
            });
        if self.browser.options_open() {
            options.into()
        } else {
            self.icon_tooltip(options, "View & sort options")
        }
    }

    pub(crate) fn table_heading(
        &self,
        label: &'static str,
        portion: u16,
        reverse: Option<bool>,
        event: Event,
    ) -> Element<'_, Message> {
        let s = self.tokens.ui_scale;
        let color = if reverse.is_some() {
            self.tokens.ui.text_primary
        } else {
            self.tokens.ui.text_muted
        }
        .to_iced();
        let size = 10. * s;
        let mut content =
            row![container(ElidedText::new(label, size, fonts::GEIST, color)).width(Fill)]
                .align_y(Alignment::Center);
        if let Some(descending) = reverse {
            content = content.push(Icon::sort(descending).view(12. * s).color(color));
        }
        self.icon_tooltip(
            button(content)
                .padding(2. * s)
                .width(Length::FillPortion(portion))
                .style(|_, status| button_ghost(&self.tokens, status))
                .on_press(Message::Browser(event)),
            label,
        )
    }

    pub(crate) fn list_rule(&self) -> Element<'_, Message> {
        container(space::horizontal())
            .height(self.tokens.metrics.border_width)
            .width(Fill)
            .style(|_| container::Style {
                background: Some(self.tokens.ui.border_subtle.to_iced().into()),
                ..Default::default()
            })
            .into()
    }
    pub(crate) fn explorer(&self, width: f32) -> Element<'_, Message> {
        let b = &self.browser;
        let dir = b.dir_ref();
        let query = b.explorer_query_ref();
        let error = b.explorer_error();
        let filter_active = b.explorer_filter_active();
        let explorer_mode = b.explorer_mode();
        let hide_favorites = b.hide_favorites();
        let expanded = b.is_expanded();
        let selected = b.explorer_selected();
        let snapshot = b.explorer_snapshot();
        let indices = b.explorer_indices();
        let scroll_epoch = b.columns_epoch();
        let filter_revision = b.filter_revision();
        let cards = b.cards_handle();
        let drag = b.drag_handle();
        let options_open = b.options_open();
        let sort_index = b.sort_index();
        let s = self.tokens.ui_scale;
        let favorites = &self.layout.explorer_favorites;
        let h = style::COMPACT_HEIGHT * s;
        let nav = self.explorer_nav(dir, width, favorites);
        let mut body = column![nav, self.list_tools(query, Some(width)), self.list_rule()];
        if !favorites.is_empty() && !hide_favorites {
            for part in self.explorer_favorite_chips(favorites, h) {
                body = body.push(part);
            }
        }
        if error.is_some() || indices.is_empty() {
            body =
                body.push(self.explorer_empty_state(dir, error.as_deref(), query, filter_active));
        } else {
            if explorer_mode == ViewMode::Table {
                let mut header = row![];
                for (i, label) in ["Name", "Size", "Type", "Modified"].into_iter().enumerate() {
                    header = header.push(self.table_heading(
                        label,
                        [35, 19, 17, 29][i],
                        (sort_index == i).then_some(b.reverse),
                        Event::Sort(i),
                    ));
                }
                body = body.push(header.padding(iced::Padding::ZERO.right(GUTTER_WIDTH)));
            }
            let columns = if explorer_mode == ViewMode::Grid {
                self.layout.grid_columns.clamp(2, 5) as usize
            } else {
                1
            };
            let model = ExplorerListModel {
                cards: Arc::clone(&cards),
                snapshot: Arc::clone(&snapshot),
                indices: Arc::clone(&indices),
                selected_index: selected
                    .as_deref()
                    .and_then(|path| snapshot.index_of_path(path)),
                expanded,
                epoch: scroll_epoch,
                content_revision: filter_revision,
                tokens: &self.tokens,
                view: explorer_mode,
                columns,
                row_height: 30. * s,
            };
            let widget = CardListWidget::new(
                model,
                cards,
                Arc::clone(&self.snapshot),
                self.project_dir.clone(),
                drag,
            );
            body = body.push(widget);
        }
        let panel = container(body.height(Fill).width(Fill).spacing(ROW_GAP * s))
            .padding([PANEL_INSET_Y * s, PANEL_INSET_X * s])
            .height(Fill)
            .width(Fill);
        let layers = iced::widget::stack![panel];
        if !options_open {
            return layers.into();
        }
        layers
            .push(
                iced::widget::mouse_area(space::horizontal().height(Fill))
                    .on_press(Message::Browser(Event::Options)),
            )
            .into()
    }

    fn explorer_nav<'a>(
        &'a self,
        dir: &Path,
        width: f32,
        favorites: &[PathBuf],
    ) -> Element<'a, Message> {
        let s = self.tokens.ui_scale;
        let h = style::COMPACT_HEIGHT * s;
        let btn = |icon, tip, event| {
            self.icon_tooltip(
                self.compact_icon(
                    icon,
                    matches!(event, Event::Favorite) && favorites.iter().any(|path| path == dir),
                    Message::Browser(event),
                ),
                tip,
            )
        };
        let mut crumbs = row![btn(
            Icon::Ellipsis,
            "Computer & Drives",
            Event::Browse(PathBuf::new())
        )]
        .spacing(4. * s);
        let depth = if width < EXPLORER_INLINE_WIDTH { 1 } else { 2 };
        let parts = dir.ancestors().take(depth).collect::<Vec<_>>();
        for path in parts.into_iter().rev() {
            let name = path.file_name().map_or_else(
                || {
                    if path.as_os_str().is_empty() {
                        "Computer".into()
                    } else {
                        path.display().to_string()
                    }
                },
                |n| n.to_string_lossy().into_owned(),
            );
            let current = path == dir;
            let color = if current {
                self.tokens.ui.text_primary
            } else {
                self.tokens.ui.text_secondary
            };
            let label = ElidedText::new(name, style::FONT_HUD * s, fonts::GEIST, color.to_iced());
            let mut crumb = container(label);
            if !current {
                crumb = crumb.max_width((width - 224.).clamp(0., 85.) * s);
            }
            crumbs = crumbs
                .push(
                    Icon::ChevronRight
                        .view(12. * s)
                        .color(self.tokens.ui.text_muted.to_iced()),
                )
                .push(
                    self.icon_tooltip(
                        button(crumb)
                            .padding([0., 3. * s])
                            .on_press(Message::Browser(Event::Browse(path.into())))
                            .style(|_, status| button_ghost(&self.tokens, status)),
                        path.display().to_string(),
                    ),
                );
        }
        let path = container(crumbs.align_y(Alignment::Center))
            .padding([0., 5. * s])
            .width(Fill)
            .center_y(h)
            .clip(true)
            .style(|_| style::segmented_item(&self.tokens, false));
        row![
            btn(Icon::ChevronLeft, "Back", Event::Back(false)),
            btn(Icon::ChevronRight, "Forward", Event::Back(true)),
            btn(
                Icon::ArrowUp,
                "Parent folder",
                Event::Browse(dir.parent().unwrap_or(Path::new("")).into())
            ),
            path,
            btn(Icon::Star, "Toggle favorite", Event::Favorite)
        ]
        .height(TOOLS_HEIGHT * s)
        .spacing(2. * s)
        .align_y(Alignment::Center)
        .into()
    }

    fn explorer_favorite_chips<'a>(
        &'a self,
        favorites: &[PathBuf],
        h: f32,
    ) -> Vec<Element<'a, Message>> {
        let s = self.tokens.ui_scale;
        let mut chips = row![].spacing(2. * s);
        for path in favorites {
            let name = path
                .file_name()
                .unwrap_or(path.as_os_str())
                .to_string_lossy();
            chips = chips.push(
                button(
                    row![
                        Icon::Star.view(13. * s),
                        text(name.into_owned()).size(style::FONT_CONTROL * s)
                    ]
                    .spacing(4. * s)
                    .align_y(Alignment::Center),
                )
                .height(h)
                .padding([0., 5. * s])
                .style(|_, st| button_ghost(&self.tokens, st))
                .on_press(Message::Browser(Event::Browse(path.clone()))),
            );
        }
        vec![
            iced::widget::scrollable(chips)
                .direction(iced::widget::scrollable::Direction::Horizontal(
                    Default::default(),
                ))
                .height(h)
                .into(),
            self.list_rule(),
        ]
    }

    fn explorer_empty_state<'a>(
        &'a self,
        dir: &Path,
        error: Option<&str>,
        query: &str,
        filter_active: bool,
    ) -> Element<'a, Message> {
        let s = self.tokens.ui_scale;
        let denied = error.is_some_and(|e| e.contains("permitted") || e.contains("denied"));
        let (title, hint) = if denied {
            ("Access denied", "Check folder permissions and try again.")
        } else if error.is_some() {
            ("Cannot open folder", "Check the location and try again.")
        } else if !query.is_empty() || filter_active {
            ("No matches", "Try another search or filter.")
        } else {
            ("Folder is empty", "Choose another folder.")
        };
        container(
            column![
                (if denied { Icon::Lock } else { Icon::Folder })
                    .view(34. * s)
                    .color(self.tokens.ui.text_secondary.to_iced()),
                text(title).size(14. * s),
                text(hint).size(style::FONT_HUD * s),
                row![
                    self.compact_button("Go Back", false, Message::Browser(Event::Back(false))),
                    self.compact_button(
                        "Retry",
                        false,
                        Message::Browser(Event::Refresh(dir.to_path_buf()))
                    )
                ]
            ]
            .spacing(6. * s)
            .align_x(Alignment::Center),
        )
        .center(Fill)
        .into()
    }

    pub(crate) fn explorer_options_layer<'a>(
        &'a self,
        editor: Element<'a, Message>,
        size: iced::Size,
        panel_top_right: Option<iced::Point>,
    ) -> Element<'a, Message> {
        let layers = iced::widget::stack![editor].width(Fill).height(Fill);
        let b = &self.browser;
        let Some(anchor) = panel_top_right.filter(|_| b.options_open()) else {
            return layers.into();
        };
        let s = self.tokens.ui_scale;
        let h = style::COMPACT_HEIGHT * s;
        let sort_index = b.sort_index();
        let item = |label: &'static str, active: bool, event| {
            let mut line = row![text(label).size(style::FONT_CONTROL * s)]
                .height(h)
                .spacing(4. * s)
                .align_y(Alignment::Center);
            if let Event::Sort(i) = event
                && let Some(reverse) = b.sort_direction(i)
            {
                line = line.push(Icon::sort(reverse).view(13. * s));
            }
            button(line)
                .width(Fill)
                .padding([0., 6. * s])
                .on_press(Message::Browser(event))
                .style(move |_, status| {
                    if active {
                        style::selected(&self.tokens, status)
                    } else {
                        button_ghost(&self.tokens, status)
                    }
                })
        };
        let mut options = column![
            item("Show hidden", b.show_hidden(), Event::Hidden),
            item("Group sequences", !b.is_expanded(), Event::Sequences),
            item("Favorites", !b.hide_favorites(), Event::FavoritesBar),
            self.list_rule()
        ];
        for (i, label) in [
            "Sort by name",
            "Sort by size",
            "Sort by type",
            "Sort by modified",
        ]
        .into_iter()
        .enumerate()
        {
            options = options.push(item(label, sort_index == i, Event::Sort(i)));
        }
        options = options.push(self.list_rule()).push(
            row![
                text("Columns").size(style::FONT_HUD * s),
                space::horizontal(),
                self.density()
            ]
            .padding([2. * s, 6. * s])
            .width(Fill)
            .align_y(Alignment::Center),
        );
        let padding = 5. * s;
        let width = 158. * s;
        let rule = self.tokens.metrics.border_width;
        let height = 8. * h + 4. * s + 2. * rule + 2. * padding;
        let rows = if anchor.x < EXPLORER_INLINE_WIDTH * s {
            3.
        } else {
            2.
        };
        let top = anchor.y + (PANEL_INSET_Y + rows * (TOOLS_HEIGHT + ROW_GAP)) * s;
        let right = anchor.x - PANEL_INSET_X * s;
        let x = (right.min(size.width) - width).max(0.);
        let y = top.min((size.height - height).max(0.));
        let menu = container(iced::widget::scrollable(options).spacing(0.))
            .padding(padding)
            .width(width)
            .style(|_| style::segmented_item(&self.tokens, false));
        layers
            .push(iced::widget::pin(iced::widget::opaque(menu)).x(x).y(y))
            .into()
    }
}

impl App {
    pub(crate) fn audio_view<'a>(&'a self, src: &'a Source) -> Option<Element<'a, Message>> {
        let asset = &src.asset;
        if asset.kind.is_visual() {
            return None;
        }
        let name = Path::new(&asset.relative_path)
            .file_name()
            .or_else(|| Path::new(&asset.fallback_absolute_path).file_name())
            .unwrap_or_default()
            .to_string_lossy();
        let info = asset
            .metadata
            .audio_streams
            .first()
            .map(|stream| {
                format!(
                    "{} | {} Hz | {} ch",
                    stream.codec, stream.sample_rate, stream.channels
                )
            })
            .unwrap_or_else(|| "Audio".into());
        let scale = self.tokens.ui_scale;
        let content = column![
            canvas(monitor::Wave::new(src, &self.tokens, &self.timeline_media))
                .width(280. * scale)
                .height(Fill),
            ElidedText::new(
                name,
                style::FONT_CONTROL * scale,
                fonts::GEIST,
                self.tokens.ui.text_primary.to_iced()
            ),
            ElidedText::new(
                format!("{info} | {:.3} s", src.len as f64 / 1e6),
                style::FONT_HUD * scale,
                fonts::GEIST_MONO,
                self.tokens.ui.text_secondary.to_iced()
            ),
        ]
        .height(Fill)
        .spacing(6. * scale)
        .align_x(Alignment::Center);
        Some(
            container(container(content).max_height(136. * scale))
                .center(Fill)
                .style(|_| panel_container(&self.tokens))
                .into(),
        )
    }
}

impl App {
    fn media_table_header(&self) -> Element<'_, Message> {
        let (active, reverse) = self.browser.media_sort_state();
        let mut header = row![];
        for (index, (portion, label)) in MEDIA_TABLE_COLUMNS.into_iter().enumerate() {
            header = header.push(self.table_heading(
                label,
                (portion * 100.0).round() as u16,
                (active == index).then_some(reverse),
                Event::MediaSort(index),
            ));
        }
        header
            .padding(iced::Padding::ZERO.right(GUTTER_WIDTH))
            .into()
    }

    pub(crate) fn media_panel_body<'a>(&'a self) -> Element<'a, Message> {
        let s = self.tokens.ui_scale;
        let project = self.snapshot.project();
        let missing_count = project
            .assets
            .values()
            .filter(|asset| asset.status == kerframe_core::AssetStatus::MissingMedia)
            .count();
        let relink_label = if missing_count > 0 {
            format!("Relink Missing ({missing_count})")
        } else {
            "Relink Missing".to_owned()
        };
        let header_buttons: Element<'a, Message> = row![
            add_button(&self.tokens, "Bin", Message::CreateBin),
            self.owned_compact_button(relink_label, missing_count > 0, Message::RelinkMissingMedia),
        ]
        .spacing(3.0 * s)
        .align_y(Alignment::Center)
        .into();
        let header = right_click_area(header_buttons, |point| {
            Message::MediaMenu(point, MediaMenuTarget::Empty)
        });
        let mut body: iced::widget::Column<'a, Message> = column![].spacing(2.0 * s);
        body = body
            .push(header)
            .push(self.list_tools(self.browser.search_ref(), None))
            .push(self.list_rule());
        if let Some((bin_id, value)) = &self.bin_rename {
            let input = text_input("Bin name", value)
                .size(style::FONT_CONTROL * s)
                .padding([2.0 * s, 4.0 * s])
                .on_input(Message::BinRenameInput)
                .on_submit(Message::CommitBinRename)
                .style(move |_, status| {
                    style::input_text(
                        &self.tokens,
                        matches!(status, text_input::Status::Focused { .. }),
                    )
                });
            let _ = bin_id;
            body = body.push(
                row![
                    input,
                    self.compact_button("OK", true, Message::CommitBinRename),
                    self.compact_icon(Icon::X, false, Message::CancelBinRename),
                ]
                .spacing(3.0 * s)
                .align_y(Alignment::Center),
            );
        }
        if project.bins.is_empty() && project.assets.is_empty() {
            body = body.push(
                text("Drop media files here to import.")
                    .size(style::FONT_HUD * s)
                    .color(self.tokens.ui.text_muted.to_iced()),
            );
        }

        {
            let rows = self.browser.build_media_rows(
                &self.snapshot,
                self.project_dir.as_deref(),
                self.layout.grid_columns.clamp(2, 5) as usize,
            );
            if self.browser.media_mode() == ViewMode::Table && !rows.rows.is_empty() {
                body = body.push(self.media_table_header());
            }
            let model = MediaListModel {
                cards: self.browser.cards_handle(),
                dir: self.project_dir.as_deref(),
                rows: Arc::clone(&rows),
                project: Arc::clone(&self.snapshot),
                tokens: &self.tokens,
                selected_asset: self.asset_selection.as_ref(),
                proxy_assets: &self.proxy_assets,
                selected_bin: self.browser.selected_bin_value(),
                renaming_bin: self.bin_rename.as_ref().map(|(id, _)| id),
            };
            let widget = CardListWidget::new(
                model,
                self.browser.cards_handle(),
                Arc::clone(&self.snapshot),
                self.project_dir.clone(),
                self.browser.drag_handle(),
            );
            body = body.push(widget);
        }
        let content: Element<'a, Message> = container(body)
            .width(Fill)
            .height(Fill)
            .padding(6.0 * s)
            .into();
        stack![
            content,
            canvas(DropTarget::pool(self.browser.drag_handle(), &self.tokens))
                .width(Fill)
                .height(Fill)
        ]
        .into()
    }
}
