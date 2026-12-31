//! Welcome, recovery, unsaved and project-settings dialogs.

use super::stacked;
use crate::app::layout::FPS;
use crate::app::layout::format_recovery_time;
use crate::app::top_bar as top_menu;
use crate::app::{
    Action, App, AspectPreset, DestructiveIntent, MediaMenuTarget, Message, PanelKind,
    ProjectSettingsField, UnsavedDecision,
};
use crate::protocol::ui_layout::{InspectorTab, LeftTab};
use iced::widget::{button, column, container, row, space, text, text_input};
use iced::widget::{mouse_area, opaque, responsive, stack};
use iced::{Alignment, Element, Fill, Length};
use iced::{Background, Border};
use kerframe_design::icons::Icon;
use kerframe_design::style;
use kerframe_design::style::button_ghost;
use kerframe_design::widgets::controls::{ButtonSize, ButtonVariant};
use kerframe_design::widgets::elided::ElidedText;
use kerframe_design::{fonts, widgets::menu::MenuWidth};

impl App {
    pub(crate) fn welcome_overlay<'a>(
        &'a self,
        base: Element<'a, Message>,
    ) -> Element<'a, Message> {
        let s = self.tokens.ui_scale;
        let mut recent: iced::widget::Column<'a, Message> = column![].spacing(2.0 * s);
        for entry in self.settings.recent_projects.iter().take(10) {
            let available = entry.is_available();
            let label = if available {
                entry.path.display().to_string()
            } else {
                format!("{} (missing)", entry.path.display())
            };
            let color = if available {
                self.tokens.ui.text_primary
            } else {
                self.tokens.ui.text_muted
            };
            recent = recent.push(
                button(
                    container(ElidedText::new(
                        label,
                        style::FONT_HUD * s,
                        fonts::GEIST_MONO,
                        color.to_iced(),
                    ))
                    .width(Fill)
                    .height(Fill)
                    .align_y(Alignment::Center),
                )
                .width(Fill)
                .height(Length::Fixed(style::COMPACT_HEIGHT * s))
                .padding([0., 8. * s])
                .style(|_, status| button_ghost(&self.tokens, status))
                .on_press(Message::OpenRecent(entry.path.clone())),
            );
        }
        let recent_list: Element<'a, Message> = if self.settings.recent_projects.is_empty() {
            text("No recent projects yet")
                .size(style::FONT_HUD * s)
                .color(self.tokens.ui.text_muted.to_iced())
                .into()
        } else {
            recent.into()
        };
        let mut card_content = column![
            text("Recent Projects")
                .size(style::FONT_HUD * s)
                .font(fonts::GEIST_MONO)
                .color(self.tokens.ui.text_secondary.to_iced()),
            recent_list,
        ]
        .spacing(10.0 * s)
        .width(Fill);
        if let Some(error) = self.action_error.as_ref() {
            card_content = card_content.push(
                text(error.as_str())
                    .size(style::FONT_HUD * s)
                    .color(self.tokens.ui.danger.to_iced()),
            );
        }
        let footer = row![
            self.control_button(
                "Open…",
                ButtonVariant::Secondary,
                ButtonSize::Modal,
                true,
                Message::OpenProject
            ),
            self.control_button(
                "New Project",
                ButtonVariant::Primary,
                ButtonSize::Modal,
                true,
                Message::NewProject
            )
        ]
        .spacing(8. * s);
        stacked(
            base,
            self.modal_shell(
                "Kerframe",
                card_content.into(),
                footer.into(),
                Message::DismissWelcome,
            ),
        )
    }
    pub(crate) fn recovery_overlay<'a>(
        &'a self,
        base: Element<'a, Message>,
    ) -> Element<'a, Message> {
        let s = self.tokens.ui_scale;
        let Some(prompt) = self.recovery_prompt.as_ref() else {
            return base;
        };
        let mut list = column![].spacing(10. * s).width(Fill);
        for (index, candidate) in prompt.candidates.iter().enumerate() {
            list = list.push(self.recovery_candidate_card(index, candidate, s));
        }
        let header = text("Crash recovery detected")
            .size(style::FONT_PRIMARY * s)
            .font(iced::Font {
                weight: iced::font::Weight::Semibold,
                ..fonts::GEIST
            })
            .color(self.tokens.ui.text_primary.to_iced());
        let body = column![
            header,
            text("Choose Recover to restore the unsaved session, or Discard to remove it. The original project file is not modified until you save.")
                .size(style::FONT_HUD * s)
                .color(self.tokens.ui.text_secondary.to_iced()),
            iced::widget::scrollable(list).height(Length::Shrink),
        ]
        .spacing(10. * s)
        .width(Fill);
        let mut contents = column![
            container(body)
                .padding(16. * s)
                .width(Fill)
                .max_height((self.viewport_size.height - 160. * s).max(160. * s))
        ]
        .width(Fill);
        if prompt.candidates.len() > 1 {
            let footer = button(style::button_label(
                "Discard All",
                style::FONT_CONTROL * s,
                None,
                false,
            ))
            .height(Length::Fixed(style::MODAL_HEIGHT * s))
            .padding([0., 12. * s])
            .on_press(Message::RecoveryDiscardAll)
            .style(|_, status| style::button_secondary(&self.tokens, status));
            let separator = container(space().width(Fill).height(self.tokens.metrics.border_width))
                .style(|_| container::Style {
                    background: Some(Background::Color(self.tokens.ui.border_subtle.to_iced())),
                    ..Default::default()
                });
            contents = contents
                .push(separator)
                .push(container(footer).padding([10. * s, 16. * s]).width(Fill));
        }
        let card = container(contents)
            .width(Length::Fixed(520. * s))
            .style(|_| style::modal_card(&self.tokens));
        let backdrop = opaque(mouse_area(space().width(Fill).height(Fill)));
        let layer = container(opaque(card))
            .width(Fill)
            .height(Fill)
            .center(Fill)
            .style(move |_| style::modal_backdrop(&self.tokens));
        let overlay: Element<'a, Message> = stack![backdrop, layer].width(Fill).height(Fill).into();
        stacked(base, overlay)
    }

    pub(crate) fn recovery_candidate_card<'a>(
        &'a self,
        index: usize,
        candidate: &'a kerframe_session::RecoveryCandidate,
        s: f32,
    ) -> Element<'a, Message> {
        let meta = &candidate.meta;
        let name = if meta.project_name.trim().is_empty() {
            "Untitled Project".to_owned()
        } else {
            meta.project_name.clone()
        };
        let reason = match meta.state {
            kerframe_session::SessionState::Panic => "Unexpected termination",
            kerframe_session::SessionState::DeviceLost => "GPU device was lost",
            kerframe_session::SessionState::Active => "Editor session ended unexpectedly",
            kerframe_session::SessionState::CleanExit => "Clean exit",
        };
        let path_label = meta.original_project_path.as_ref().map_or_else(
            || "Unsaved project".to_owned(),
            |path| path.display().to_string(),
        );
        let replay = match candidate.source {
            kerframe_session::RecoverySource::CheckpointWithJournal { replayed_ops, .. } => {
                format!(" | {replayed_ops} journal ops")
            }
            kerframe_session::RecoverySource::CheckpointOnly => " | checkpoint".to_owned(),
            kerframe_session::RecoverySource::EmergencyDump => " | emergency dump".to_owned(),
            kerframe_session::RecoverySource::RollingAutosave => " | rolling autosave".to_owned(),
        };
        let mut info = column![
            row![
                text(name)
                    .size(style::FONT_PRIMARY * s)
                    .font(iced::Font {
                        weight: iced::font::Weight::Semibold,
                        ..fonts::GEIST
                    })
                    .color(self.tokens.ui.text_primary.to_iced()),
                space::horizontal(),
                text(format!("rev {}", candidate.effective_revision))
                    .size(style::FONT_HUD * s)
                    .font(fonts::GEIST_MONO)
                    .color(self.tokens.ui.text_secondary.to_iced()),
            ]
            .align_y(Alignment::Center)
            .width(Fill),
            text(format!(
                "{reason} | {} | {}{}",
                format_recovery_time(candidate.updated_at_unix_s),
                path_label,
                replay
            ))
            .size(style::FONT_HUD * s)
            .font(fonts::GEIST_MONO)
            .color(self.tokens.ui.text_secondary.to_iced())
            .width(Fill),
        ]
        .spacing(4. * s)
        .width(Fill);
        if candidate.original_modified_externally {
            let warning = container(
                text("Original project file changed on disk since this backup was created")
                    .size(style::FONT_HUD * s)
                    .color(self.tokens.ui.warning.to_iced()),
            )
            .padding([4. * s, 7. * s])
            .width(Fill)
            .style(|_| container::Style {
                border: Border {
                    color: self.tokens.ui.warning.to_iced(),
                    width: self.tokens.metrics.border_width,
                    radius: self.tokens.metrics.radius_sm.into(),
                },
                ..Default::default()
            });
            info = info.push(warning);
        }
        let (recover_button, discard_button) = self.recovery_action_buttons(index, s);
        info = info.push(
            row![space::horizontal(), discard_button, recover_button]
                .spacing(8. * s)
                .align_y(Alignment::Center),
        );
        container(info)
            .padding(10. * s)
            .width(Fill)
            .style(|_| style::card_surface(&self.tokens))
            .into()
    }

    pub(crate) fn recovery_action_buttons<'a>(
        &'a self,
        index: usize,
        s: f32,
    ) -> (Element<'a, Message>, Element<'a, Message>) {
        let tokens = &self.tokens;
        let recover: Element<'a, Message> = button(style::button_label(
            "Recover",
            style::FONT_CONTROL * s,
            None,
            false,
        ))
        .height(Length::Fixed(style::MODAL_HEIGHT * s))
        .padding([0., 12. * s])
        .on_press(Message::RecoveryRecover(index))
        .style(move |_, status| style::button_primary(tokens, status))
        .into();
        let discard: Element<'a, Message> = button(style::button_label(
            "Discard",
            style::FONT_CONTROL * s,
            None,
            false,
        ))
        .height(Length::Fixed(style::MODAL_HEIGHT * s))
        .padding([0., 12. * s])
        .on_press(Message::RecoveryDiscard(index))
        .style(|_, status| style::button_danger(&self.tokens, status))
        .into();
        (recover, discard)
    }

    pub(crate) fn unsaved_overlay<'a>(
        &'a self,
        base: Element<'a, Message>,
    ) -> Element<'a, Message> {
        let s = self.tokens.ui_scale;
        let action_label = match self.unsaved_prompt.as_ref() {
            Some(DestructiveIntent::NewProject) => "create a new project",
            Some(DestructiveIntent::Open | DestructiveIntent::OpenRecent(_)) => {
                "open another project"
            }
            Some(DestructiveIntent::CloseWindow) | None => "close the window",
        };
        let body = text(format!(
            "Save changes to \"{}\" before you {action_label}?",
            self.snapshot.project().metadata.name
        ))
        .size(style::FONT_HUD * s)
        .color(self.tokens.ui.text_secondary.to_iced());
        let footer = row![
            self.control_button(
                "Save",
                ButtonVariant::Primary,
                ButtonSize::Modal,
                true,
                Message::UnsavedDecision(UnsavedDecision::Save)
            ),
            self.control_button(
                "Don't Save",
                ButtonVariant::Secondary,
                ButtonSize::Modal,
                true,
                Message::UnsavedDecision(UnsavedDecision::DontSave)
            ),
            self.control_button(
                "Cancel",
                ButtonVariant::Secondary,
                ButtonSize::Modal,
                true,
                Message::UnsavedDecision(UnsavedDecision::Cancel)
            ),
        ]
        .spacing(8. * s);
        stacked(
            base,
            self.modal_shell(
                "Unsaved changes",
                body.into(),
                footer.into(),
                Message::UnsavedDecision(UnsavedDecision::Cancel),
            ),
        )
    }
    pub(crate) fn marker_rename_overlay<'a>(
        &'a self,
        base: Element<'a, Message>,
    ) -> Element<'a, Message> {
        let s = self.tokens.ui_scale;
        let Some((_, value)) = self.marker_rename.as_ref() else {
            return base;
        };
        let input = text_input("Marker name", value)
            .id(iced::widget::Id::from("marker-rename"))
            .size(style::FONT_CONTROL * s)
            .width(Fill)
            .padding([4.0 * s, 6.0 * s])
            .on_input(Message::MarkerRenameInput)
            .on_submit(Message::CommitMarkerRename)
            .style(|_, status| {
                style::input_text(
                    &self.tokens,
                    matches!(status, text_input::Status::Focused { .. }),
                )
            });
        let body = column![
            text("Marker name")
                .size(style::FONT_HUD * s)
                .color(self.tokens.ui.text_secondary.to_iced()),
            input,
        ]
        .spacing(4.0 * s)
        .width(Fill);
        let footer = row![
            self.control_button(
                "Cancel",
                ButtonVariant::Secondary,
                ButtonSize::Modal,
                true,
                Message::CancelMarkerRename
            ),
            self.control_button(
                "Save",
                ButtonVariant::Primary,
                ButtonSize::Modal,
                true,
                Message::CommitMarkerRename
            )
        ]
        .spacing(8. * s);
        stacked(
            base,
            self.modal_shell(
                "Rename Marker",
                body.into(),
                footer.into(),
                Message::CancelMarkerRename,
            ),
        )
    }
    pub(crate) fn project_settings_overlay<'a>(
        &'a self,
        base: Element<'a, Message>,
    ) -> Element<'a, Message> {
        let s = self.tokens.ui_scale;
        let Some(draft) = self.project_settings.as_ref() else {
            return base;
        };
        let body = self.project_settings_body(draft, s);
        let footer = row![
            self.control_button(
                "Cancel",
                ButtonVariant::Secondary,
                ButtonSize::Modal,
                true,
                Message::CancelProjectSettings
            ),
            self.control_button(
                "Apply",
                ButtonVariant::Primary,
                ButtonSize::Modal,
                true,
                Message::ApplyProjectSettings
            )
        ]
        .spacing(8. * s);
        stacked(
            base,
            self.modal_shell(
                "Project Settings",
                body,
                footer.into(),
                Message::CancelProjectSettings,
            ),
        )
    }

    pub(crate) fn project_settings_field<'a>(
        &'a self,
        label: &'a str,
        value: &'a str,
        kind: ProjectSettingsField,
        s: f32,
    ) -> Element<'a, Message> {
        let input = text_input("", value)
            .size(style::FONT_CONTROL * s)
            .width(Fill)
            .padding([4.0 * s, 6.0 * s])
            .on_input(move |value| Message::ProjectSettingsInput(kind, value))
            .style(|_, status| {
                style::input_numeric(
                    &self.tokens,
                    matches!(status, text_input::Status::Focused { .. }),
                )
            });
        column![
            text(label)
                .size(style::FONT_HUD * s)
                .color(self.tokens.ui.text_secondary.to_iced()),
            input,
        ]
        .spacing(2.0 * s)
        .width(Fill)
        .into()
    }

    pub(crate) fn project_settings_fps_section<'a>(
        &'a self,
        draft: &'a crate::app::ProjectSettingsDraft,
        s: f32,
    ) -> Element<'a, Message> {
        let current = FPS
            .iter()
            .find(|(_, n, d)| {
                !draft.custom && draft.fps_num == n.to_string() && draft.fps_den == d.to_string()
            })
            .map_or("Custom", |v| v.0);
        let rates = FPS
            .iter()
            .map(|v| v.0)
            .chain(["Custom"])
            .collect::<Vec<_>>();
        let mut fps = column![
            row![
                text("FPS").size(style::FONT_CONTROL * s),
                iced::widget::pick_list(rates, Some(current), Message::Fps)
                    .handle(Icon::pick_handle(13. * s))
                    .text_size(style::FONT_CONTROL * s)
                    .padding([4. * s, 6. * s])
                    .style(|_, status| {
                        style::pick_list_style(
                            &self.tokens,
                            !matches!(status, iced::widget::pick_list::Status::Active),
                        )
                    })
            ]
            .spacing(10. * s)
            .align_y(Alignment::Center)
        ]
        .spacing(4. * s);
        if current == "Custom" {
            fps = fps.push(
                row![
                    self.project_settings_field(
                        "Numerator",
                        &draft.fps_num,
                        ProjectSettingsField::FpsNum,
                        s
                    ),
                    self.project_settings_field(
                        "Denominator",
                        &draft.fps_den,
                        ProjectSettingsField::FpsDen,
                        s
                    )
                ]
                .spacing(8. * s),
            );
        }
        fps.into()
    }

    pub(crate) fn project_settings_aspect_row<'a>(
        &'a self,
        draft: &'a crate::app::ProjectSettingsDraft,
        s: f32,
    ) -> Element<'a, Message> {
        let ratio = draft.width.parse::<u32>().unwrap_or_default() as f64
            / draft.height.parse::<u32>().unwrap_or_default() as f64;
        self.segment(
            row![
                self.segment_button(
                    "16:9",
                    (ratio - 16. / 9.).abs() < 0.001,
                    Message::ProjectSettingsAspect(AspectPreset::Widescreen16x9)
                ),
                self.segment_button(
                    "9:16",
                    (ratio - 9. / 16.).abs() < 0.001,
                    Message::ProjectSettingsAspect(AspectPreset::Vertical9x16)
                ),
                self.segment_button(
                    "1:1",
                    (ratio - 1.).abs() < 0.001,
                    Message::ProjectSettingsAspect(AspectPreset::Square1x1)
                ),
            ]
            .spacing(s)
            .into(),
        )
    }

    pub(crate) fn project_settings_match_first_row(&self, s: f32) -> Element<'_, Message> {
        let policy = |value: kerframe_core::settings::MatchFirstClipPolicy, label: &'static str| {
            self.segment_button(
                label,
                self.settings.general.match_first_clip == value,
                Message::SetMatchFirstClipPolicy(value),
            )
        };
        row![
            text("Match First Clip:")
                .size(style::FONT_HUD * s)
                .color(self.tokens.ui.text_secondary.to_iced()),
            self.segment(
                row![
                    policy(kerframe_core::settings::MatchFirstClipPolicy::Ask, "Ask"),
                    policy(
                        kerframe_core::settings::MatchFirstClipPolicy::Always,
                        "Always"
                    ),
                    policy(
                        kerframe_core::settings::MatchFirstClipPolicy::Never,
                        "Never"
                    ),
                ]
                .spacing(s)
                .into()
            )
        ]
        .spacing(8. * s)
        .align_y(Alignment::Center)
        .into()
    }

    pub(crate) fn project_settings_body<'a>(
        &'a self,
        draft: &'a crate::app::ProjectSettingsDraft,
        s: f32,
    ) -> Element<'a, Message> {
        let error = if let Some(error) = self.action_error.as_ref() {
            text(error.as_str())
                .size(style::FONT_HUD * s)
                .color(self.tokens.ui.danger.to_iced())
        } else {
            text("")
                .size(style::FONT_HUD * s)
                .color(self.tokens.ui.text_muted.to_iced())
        };
        column![
            self.project_settings_aspect_row(draft, s),
            row![
                self.project_settings_field("Width", &draft.width, ProjectSettingsField::Width, s),
                self.project_settings_field(
                    "Height",
                    &draft.height,
                    ProjectSettingsField::Height,
                    s
                ),
            ]
            .spacing(8.0 * s),
            self.project_settings_fps_section(draft, s),
            self.project_settings_field(
                "Sample rate (Hz)",
                &draft.sample_rate,
                ProjectSettingsField::SampleRate,
                s,
            ),
            text("Color space: BT.709")
                .size(style::FONT_HUD * s)
                .color(self.tokens.ui.text_secondary.to_iced()),
            self.project_settings_match_first_row(s),
            error,
        ]
        .spacing(10. * s)
        .into()
    }

    pub(crate) fn open_recent_submenu<'a>(
        &'a self,
        metrics: &top_menu::OpenRecentMetrics,
    ) -> Element<'a, Message> {
        let s = self.tokens.ui_scale;
        let row_height = style::CONTROL_HEIGHT * s;
        let inner_width = (metrics.width - top_menu::SUBMENU_HORIZONTAL_PADDING * s).max(0.0);
        let mut items: iced::widget::Column<'a, Message> = column![];
        if self.settings.recent_projects.is_empty() {
            items = items.push(
                container(
                    text("No recent projects")
                        .size(style::FONT_CONTROL * s)
                        .color(self.tokens.ui.text_muted.to_iced()),
                )
                .padding([0., 8. * s])
                .height(Length::Fixed(row_height))
                .align_y(Alignment::Center)
                .width(Fill),
            );
        } else {
            let gap = 6.0 * s;
            let text_width = (inner_width - gap).max(0.0);
            let name_width = text_width * 0.55;
            let path_width = (text_width - name_width).max(0.0);
            for entry in &self.settings.recent_projects {
                let available = entry.is_available();
                let (name, mut path) = top_menu::recent_row_labels(&entry.path);
                if !available {
                    path.push_str(" (missing)");
                }
                let primary = if available {
                    self.tokens.ui.text_primary
                } else {
                    self.tokens.ui.text_muted
                };
                let row = row![
                    container(ElidedText::new(
                        name,
                        style::FONT_CONTROL * s,
                        fonts::GEIST,
                        primary.to_iced(),
                    ))
                    .width(Length::Fixed(name_width))
                    .height(Fill)
                    .align_y(Alignment::Center)
                    .clip(true),
                    container(ElidedText::new(
                        std::mem::take(&mut path),
                        style::FONT_HUD * s,
                        fonts::GEIST_MONO,
                        self.tokens.ui.text_muted.to_iced(),
                    ))
                    .width(Length::Fixed(path_width))
                    .height(Fill)
                    .align_y(Alignment::Center)
                    .clip(true),
                ]
                .spacing(gap)
                .align_y(Alignment::Center);
                let content = container(row)
                    .width(Fill)
                    .height(Fill)
                    .align_y(Alignment::Center)
                    .clip(true);
                items = items.push(
                    button(content)
                        .width(Fill)
                        .height(Length::Fixed(row_height))
                        .padding([0., 8. * s])
                        .style(|_, status| button_ghost(&self.tokens, status))
                        .on_press_maybe(available.then(|| Message::OpenRecent(entry.path.clone()))),
                );
            }
        }
        let scroll = iced::widget::scrollable(items)
            .width(Fill)
            .height(Length::Fixed(metrics.scroll_height));
        container(scroll)
            .width(Length::Fixed(metrics.width))
            .height(Length::Fixed(metrics.height))
            .padding(4. * s)
            .clip(true)
            .style(|_| self.menu_style())
            .into()
    }

    pub(crate) fn media_menu_overlay<'a>(
        &'a self,
        base: Element<'a, Message>,
    ) -> Element<'a, Message> {
        let scale = self.tokens.ui_scale;
        let Some((point, target)) = self.media_menu.clone() else {
            return base;
        };
        let backdrop: Element<'a, Message> = opaque(
            mouse_area(space().width(Fill).height(Fill))
                .on_press(Message::Action(Action::Close))
                .on_right_press(Message::Action(Action::Close)),
        );
        let layer = responsive(move |size| {
            let mut groups: Vec<Vec<(String, Message)>> = Vec::new();
            match &target {
                MediaMenuTarget::Bin(bin_id) => {
                    groups.push(vec![
                        (
                            "New Child Bin".to_owned(),
                            Message::CreateChildBin(bin_id.clone()),
                        ),
                        (
                            "Rename Bin".to_owned(),
                            Message::BeginRenameBin(bin_id.clone()),
                        ),
                    ]);
                    groups.push(vec![(
                        "Remove Bin".to_owned(),
                        Message::RemoveBin(bin_id.clone()),
                    )]);
                }
                MediaMenuTarget::Asset(asset_id) => {
                    let mut moves = vec![(
                        "Move to Root".to_owned(),
                        Message::MoveAssetToBin(asset_id.clone(), None),
                    )];
                    for bin in &self.snapshot.project().bins {
                        moves.push((
                            format!("Move to {}", bin.name),
                            Message::MoveAssetToBin(asset_id.clone(), Some(bin.id.clone())),
                        ));
                    }
                    groups.push(moves);
                    groups.push(vec![(
                        "Relink Missing Media…".to_owned(),
                        Message::RelinkMissingMedia,
                    )]);
                }
                MediaMenuTarget::Empty => {
                    groups.push(vec![("New Bin".to_owned(), Message::CreateBin)]);
                    groups.push(vec![(
                        "Relink Missing Media…".to_owned(),
                        Message::RelinkMissingMedia,
                    )]);
                }
            }
            let rule_count = groups.len().saturating_sub(1);
            let item_count: usize = groups.iter().map(Vec::len).sum();
            let mut choices = column![];
            let mut widths = MenuWidth::new(scale);
            for (index, group) in groups.into_iter().enumerate() {
                if index > 0 {
                    choices = choices.push(self.menu_rule());
                }
                for (label, msg) in group {
                    widths.add(&label, None, false);
                    choices = choices.push(self.menu_entry_owned(label, msg));
                }
            }
            self.context_menu_panel(choices, widths.width(), item_count, rule_count, size, point)
        });
        stacked(stacked(base, backdrop), layer.into())
    }

    pub(crate) fn panel_menu_overlay<'a>(
        &'a self,
        base: Element<'a, Message>,
    ) -> Element<'a, Message> {
        let scale = self.tokens.ui_scale;
        let Some((point, kind)) = self.panel_menu else {
            return base;
        };
        let backdrop: Element<'a, Message> = opaque(
            mouse_area(space().width(Fill).height(Fill))
                .on_press(Message::Action(Action::Close))
                .on_right_press(Message::Action(Action::Close)),
        );
        let layer = responsive(move |size| {
            let mut groups: Vec<Vec<(&'static str, Message)>> = Vec::new();
            groups.push(vec![(
                match kind {
                    PanelKind::Left => "Hide Left Panel",
                    PanelKind::Inspector => "Hide Inspector",
                    PanelKind::Timeline => "Hide Timeline",
                },
                Message::TogglePanel(kind),
            )]);
            let mut tabs: Vec<(&'static str, Message)> = Vec::new();
            match kind {
                PanelKind::Left => {
                    tabs.extend([
                        ("Explorer tab", Message::SetLeftTab(LeftTab::Explorer)),
                        ("Media tab", Message::SetLeftTab(LeftTab::Media)),
                        ("Effects tab", Message::SetLeftTab(LeftTab::Effects)),
                        ("History tab", Message::SetLeftTab(LeftTab::History)),
                    ]);
                }
                PanelKind::Inspector => {
                    tabs.extend([
                        ("Video tab", Message::SetInspectorTab(InspectorTab::Video)),
                        ("Color tab", Message::SetInspectorTab(InspectorTab::Color)),
                        ("Audio tab", Message::SetInspectorTab(InspectorTab::Audio)),
                        (
                            "Effects tab",
                            Message::SetInspectorTab(InspectorTab::Effects),
                        ),
                        ("Info tab", Message::SetInspectorTab(InspectorTab::FileInfo)),
                    ]);
                }
                PanelKind::Timeline => {}
            }
            if !tabs.is_empty() {
                groups.push(tabs);
            }
            groups.push(vec![("Reset Layout", Message::ResetLayout)]);
            let rule_count = groups.len().saturating_sub(1);
            let item_count: usize = groups.iter().map(Vec::len).sum();
            let mut choices = column![];
            let mut widths = MenuWidth::new(scale);
            for (index, group) in groups.into_iter().enumerate() {
                if index > 0 {
                    choices = choices.push(self.menu_rule());
                }
                for (label, msg) in group {
                    widths.add(label, None, false);
                    choices = choices.push(self.menu_entry(label, msg));
                }
            }
            self.context_menu_panel(choices, widths.width(), item_count, rule_count, size, point)
        });
        stacked(stacked(base, backdrop), layer.into())
    }
}

impl App {
    pub(crate) fn modal_shell<'a>(
        &'a self,
        title: &'static str,
        body: Element<'a, Message>,
        footer: Element<'a, Message>,
        close: Message,
    ) -> Element<'a, Message> {
        let s = self.tokens.ui_scale;
        let rule = || {
            let color = self.tokens.ui.border_subtle.to_iced();
            container(space())
                .width(Fill)
                .height(Length::Fixed(self.tokens.metrics.border_width))
                .style(move |_| container::Style {
                    background: Some(color.into()),
                    ..Default::default()
                })
        };
        let header_height = 36. * s;
        let footer_padding = 10. * s;
        let rule_height = self.tokens.metrics.border_width;
        let head = container(
            row![
                text(title)
                    .size(style::FONT_PRIMARY * s)
                    .font(iced::Font {
                        weight: iced::font::Weight::Semibold,
                        ..fonts::GEIST
                    })
                    .color(self.tokens.ui.text_primary.to_iced()),
                space::horizontal(),
                self.dismiss_button(style::CONTROL_HEIGHT, close.clone())
            ]
            .align_y(Alignment::Center),
        )
        .height(Length::Fixed((header_height - rule_height).max(0.0)))
        .padding([0., 12. * s])
        .width(Fill)
        .align_y(Alignment::Center);
        let footer_height = style::MODAL_HEIGHT * s + 2. * footer_padding;
        let body_height = self.viewport_size.height - header_height - rule_height - footer_height;
        let body = container(
            iced::widget::scrollable(container(body).padding(16. * s).width(Fill)).spacing(0.),
        )
        .max_height(body_height.max(0.));
        let footer = container(row![space::horizontal(), footer])
            .padding([footer_padding, 16. * s])
            .width(Fill)
            .align_y(Alignment::Center);
        let card = container(column![head, rule(), body, rule(), footer])
            .width(Length::Fixed(460. * s))
            .style(|_| style::modal_card(&self.tokens));
        self.modal_layer(card.into(), Some(close))
    }

    pub(crate) fn modal_layer<'a>(
        &'a self,
        content: Element<'a, Message>,
        on_dismiss: Option<Message>,
    ) -> Element<'a, Message> {
        let mut backdrop = mouse_area(space().width(Fill).height(Fill));
        if let Some(message) = on_dismiss {
            backdrop = backdrop.on_press(message);
        }
        let backdrop: Element<'a, Message> = opaque(backdrop);
        let layer = container(opaque(content))
            .width(Fill)
            .height(Fill)
            .center(Fill)
            .style(move |_| style::modal_backdrop(&self.tokens));
        stack![backdrop, layer].width(Fill).height(Fill).into()
    }
}

impl App {
    pub(crate) fn dismiss_button(&self, size: f32, msg: Message) -> Element<'_, Message> {
        let s = self.tokens.ui_scale;
        button(
            container(
                Icon::X
                    .view(14. * s)
                    .color(self.tokens.ui.text_secondary.to_iced()),
            )
            .center(Fill),
        )
        .width(Length::Fixed(size * s))
        .height(Length::Fixed(size * s))
        .padding(0)
        .on_press(msg)
        .style(|_, status| button_ghost(&self.tokens, status))
        .into()
    }
}
