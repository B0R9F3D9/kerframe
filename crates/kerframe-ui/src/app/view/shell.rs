//! Main editor shell: left panel, overlays and top menu composition.

use super::stacked;
use crate::app::{App, Message, TopMenu};

use crate::app::layout::TopMenuGroup;
use crate::app::layout::{
    top_menu_cmd_hint, top_menu_edit_groups, top_menu_file_groups, top_menu_shift_hint,
};
use crate::panes::browser;
use crate::protocol::ui_layout::{LeftTab, UiLayout};
use crate::protocol::{PanelKind, SubmenuId};
use iced::Border;
use iced::widget::{canvas, column, container, row, space, text};
use iced::widget::{mouse_area, opaque, pin, stack};
use iced::{Alignment, Element, Fill, Length};
use kerframe_core::EditSource;
use kerframe_design::style;
use kerframe_design::style::panel_container;
use kerframe_design::widgets::elided::ElidedText;
use kerframe_design::{fonts, widgets::menu::MenuWidth};
use kerframe_render::PreviewScale;

impl App {
    pub(crate) fn left_panel<'a>(&'a self, layout: &UiLayout) -> Element<'a, Message> {
        let s = self.tokens.ui_scale;
        let tabs: [(&str, LeftTab); 4] = [
            ("Explorer", LeftTab::Explorer),
            ("Media", LeftTab::Media),
            ("Effects", LeftTab::Effects),
            ("History", LeftTab::History),
        ];
        let mut tab_row = row![].spacing(2.0 * s).align_y(Alignment::Center);
        for (label, tab) in tabs {
            let button = self.tab(
                label,
                layout.active_left_tab == tab,
                Message::SetLeftTab(tab),
            );
            let button: Element<'a, Message> = if tab == LeftTab::Media {
                iced::widget::stack![
                    button,
                    canvas(browser::DropTarget::pool(
                        self.browser.drag_handle(),
                        &self.tokens
                    ))
                    .width(Fill)
                    .height(Fill)
                ]
                .width(Length::Shrink)
                .height(Length::Shrink)
                .into()
            } else {
                button
            };
            tab_row = tab_row.push(button);
        }
        let header = self.panel_header(PanelKind::Left, tab_row.into());
        let body: Element<'a, Message> = match layout.active_left_tab {
            LeftTab::Media => self.media_panel_body(),
            LeftTab::History => self.history_panel_body(),
            LeftTab::Explorer => self.explorer(layout.left_width_px),
            LeftTab::Effects => container(
                text("No effects available")
                    .size(style::FONT_CONTROL * s)
                    .color(self.tokens.ui.text_muted.to_iced()),
            )
            .center(Fill)
            .into(),
        };
        container(column![header, container(body).height(Fill)].height(Fill))
            .width(Fill)
            .height(Fill)
            .clip(true)
            .style(|_| panel_container(&self.tokens))
            .into()
    }

    fn history_panel_body<'a>(&'a self) -> Element<'a, Message> {
        let s = self.tokens.ui_scale;
        let entries = self.engine.history_entries();
        if entries.is_empty() {
            return container(
                text("No edits yet")
                    .size(style::FONT_CONTROL * s)
                    .color(self.tokens.ui.text_muted.to_iced()),
            )
            .center(Fill)
            .into();
        }
        let mut list = column![].spacing(s);
        for entry in entries.into_iter().rev() {
            let tag = match entry.source {
                EditSource::Human => "[UI]",
                EditSource::Agent => "[MCP]",
            };
            let current = entry.state == kerframe_core::HistoryState::Current;
            let color = match entry.state {
                kerframe_core::HistoryState::Current => self.tokens.ui.text_primary,
                kerframe_core::HistoryState::Applied => self.tokens.ui.text_secondary,
                kerframe_core::HistoryState::Redoable => self.tokens.ui.text_muted,
            };
            let indicator_color = if current {
                self.tokens.ui.text_primary.to_iced()
            } else {
                iced::Color::TRANSPARENT
            };
            let indicator = container(space())
                .width(Length::Fixed(2.0 * s))
                .height(Fill)
                .style(move |_| container::Style {
                    background: Some(indicator_color.into()),
                    ..Default::default()
                });
            let badge_tokens = self.tokens.clone();
            let badge = container(
                text(tag)
                    .size(9.0 * s)
                    .font(fonts::GEIST_MONO)
                    .wrapping(text::Wrapping::None)
                    .color(self.tokens.ui.text_muted.to_iced()),
            )
            .padding([1.0 * s, 4.0 * s])
            .style(move |_| container::Style {
                background: Some(badge_tokens.ui.bg_base.to_iced().into()),
                border: Border {
                    color: badge_tokens.ui.border_subtle.to_iced(),
                    width: badge_tokens.metrics.border_width,
                    radius: badge_tokens.metrics.radius_sm.into(),
                },
                ..Default::default()
            });
            let row = row![
                indicator,
                container(ElidedText::new(
                    entry.label,
                    style::FONT_HUD * s,
                    fonts::GEIST,
                    color.to_iced(),
                ))
                .padding([0., 8.0 * s])
                .width(Fill)
                .height(Fill)
                .align_y(Alignment::Center)
                .clip(true),
                container(badge)
                    .padding(iced::Padding {
                        top: 0.,
                        right: 8.0 * s,
                        bottom: 0.,
                        left: 0.,
                    })
                    .height(Fill)
                    .align_y(Alignment::Center),
            ]
            .align_y(Alignment::Center)
            .width(Fill);
            let background = if current {
                Some(self.tokens.ui.bg_surface.to_iced())
            } else {
                None
            };
            list = list.push(
                mouse_area(
                    container(row)
                        .width(Fill)
                        .height(Length::Fixed(22.0 * s))
                        .style(move |_| container::Style {
                            background: background.map(Into::into),
                            ..Default::default()
                        }),
                )
                .on_press(Message::Browser(browser::Event::Jump(entry.index))),
            );
        }
        iced::widget::scrollable(list.padding([4.0 * s, 4.0 * s])).into()
    }

    // ----- Overlays -----

    pub(crate) fn shell_overlays<'a>(&'a self, base: Element<'a, Message>) -> Element<'a, Message> {
        let mut result = if let Some(active) = self.active_menu {
            self.top_menu_overlay(base, active)
        } else {
            stack![base].width(Fill).height(Fill).into()
        };
        if self.panel_menu.is_some() {
            result = self.panel_menu_overlay(result);
        }
        if self.media_menu.is_some() {
            result = self.media_menu_overlay(result);
        }
        if self.marker_rename.is_some() {
            result = self.marker_rename_overlay(result);
        }
        if self.project_settings.is_some() {
            result = self.project_settings_overlay(result);
        }
        if self.unsaved_prompt.is_some() {
            result = self.unsaved_overlay(result);
        }
        if self.show_welcome {
            result = self.welcome_overlay(result);
        }
        if self.recovery_prompt.is_some() {
            result = self.recovery_overlay(result);
        }
        if let Some(modal) = self.settings_modal.as_ref() {
            let view = crate::modals::settings::view(modal, &self.tokens, self.viewport_size)
                .map(Message::Settings);
            result = stacked(
                result,
                self.modal_layer(
                    view,
                    Some(Message::Settings(
                        crate::modals::settings::SettingsMessage::Close,
                    )),
                ),
            );
        }
        result
    }

    fn top_menu_overlay<'a>(
        &'a self,
        base: Element<'a, Message>,
        active: TopMenu,
    ) -> Element<'a, Message> {
        let s = self.tokens.ui_scale;
        let groups = self.top_menu_groups(active);
        let mut items = column![];
        let mut widths = MenuWidth::new(s);
        for (group_index, group) in groups.into_iter().enumerate() {
            if group_index > 0 {
                items = items.push(self.menu_rule());
            }
            for (title, msg, checked, hint) in group {
                let resolved_hint = Self::menu_hint(title, hint.as_deref());
                widths.add(title, Some(&resolved_hint), checked.is_some());
                let highlighted = matches!(msg, Message::OpenRecentMenu)
                    && self.submenu_open == Some(SubmenuId::OpenRecent);
                items = items.push(self.menu_entry_stated_highlighted(
                    title.to_owned(),
                    msg,
                    checked,
                    hint.as_deref(),
                    highlighted,
                ));
            }
        }
        let popup = container(items)
            .padding(4. * s)
            .width(widths.width())
            .clip(true)
            .style(|_| self.menu_style());
        let backdrop = opaque(
            mouse_area(space().width(Fill).height(Fill))
                .on_press(Message::CloseTopMenu)
                .on_right_press(Message::CloseTopMenu),
        );
        let mut layers = stack![
            base,
            backdrop,
            pin(opaque(popup))
                .x(active.popup_x() * s)
                .y(crate::protocol::ui_layout::TOP_MENU_BAR_HEIGHT * s)
        ];
        if active == TopMenu::File && self.submenu_open == Some(SubmenuId::OpenRecent) {
            let metrics = self.open_recent_metrics();
            let layout = self.top_menu_layout();
            let submenu = self.open_recent_submenu(&metrics);
            layers = layers.push(pin(opaque(submenu)).x(layout.submenu.x).y(layout.submenu.y));
        }
        layers.width(Fill).height(Fill).into()
    }

    fn top_menu_groups(&self, active: TopMenu) -> Vec<TopMenuGroup> {
        match active {
            TopMenu::File => top_menu_file_groups(),
            TopMenu::Edit => top_menu_edit_groups(),
            TopMenu::View => self.top_menu_view_groups(),
        }
    }

    fn top_menu_view_groups(&self) -> Vec<TopMenuGroup> {
        let effective = self.effective_layout(self.viewport_size);
        vec![
            vec![
                (
                    "Left panel",
                    Message::TogglePanel(PanelKind::Left),
                    Some(!effective.left_collapsed),
                    Some(top_menu_shift_hint("1")),
                ),
                (
                    "Inspector",
                    Message::TogglePanel(PanelKind::Inspector),
                    Some(!effective.inspector_collapsed),
                    Some(top_menu_shift_hint("2")),
                ),
                (
                    "Timeline",
                    Message::TogglePanel(PanelKind::Timeline),
                    Some(!effective.timeline_collapsed),
                    Some(top_menu_shift_hint("3")),
                ),
                ("Reset layout", Message::ResetLayout, Some(false), None),
            ],
            vec![
                (
                    "Full resolution",
                    Message::SetPreviewScale(PreviewScale::Full),
                    Some(self.preview_scale == PreviewScale::Full),
                    Some(top_menu_cmd_hint("1")),
                ),
                (
                    "Half resolution",
                    Message::SetPreviewScale(PreviewScale::Half),
                    Some(self.preview_scale == PreviewScale::Half),
                    Some(top_menu_cmd_hint("2")),
                ),
                (
                    "Quarter resolution",
                    Message::SetPreviewScale(PreviewScale::Quarter),
                    Some(self.preview_scale == PreviewScale::Quarter),
                    Some(top_menu_cmd_hint("3")),
                ),
                (
                    "Eighth resolution",
                    Message::SetPreviewScale(PreviewScale::Eighth),
                    Some(self.preview_scale == PreviewScale::Eighth),
                    Some(top_menu_cmd_hint("4")),
                ),
            ],
        ]
    }
}
