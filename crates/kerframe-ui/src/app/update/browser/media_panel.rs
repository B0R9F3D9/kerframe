use crate::app::App;
use crate::browser_types::ViewMode;
use crate::panes::browser::list::{CardListWidget, GUTTER_WIDTH};
use crate::panes::browser::media_panel::{MEDIA_TABLE_COLUMNS, MediaListModel, plan_relink};
use crate::panes::browser::{DropTarget, Event};
use crate::protocol::{MediaMenuTarget, Message, RelinkTarget};
use iced::{
    Alignment, Element, Fill, Task,
    widget::{column, container, row, stack, text, text_input},
};
use kerframe_core::{AssetId, EditCommand, EditSource, MediaBinId, Transaction};
use kerframe_design::{style, widgets::menu::right_click_area};
use std::path::PathBuf;

impl App {
    pub(crate) fn create_bin_action(&mut self, parent: Option<MediaBinId>) -> Task<Message> {
        let id = self.engine.fresh_media_bin_id("bin");
        let next_number = self.snapshot.project().bins.len() + 1;
        let label = format!("New Folder {next_number}");
        let _ = self.apply_transaction(Transaction::new(
            "Create bin",
            EditSource::Human,
            vec![EditCommand::CreateBin {
                bin_id: id,
                name: label,
                parent_id: parent,
            }],
        ));
        self.media_menu = None;
        Task::none()
    }

    pub(crate) fn commit_bin_rename(&mut self) {
        let Some((bin_id, name)) = self.bin_rename.take() else {
            return;
        };
        let _ = self.apply_transaction(Transaction::new(
            "Rename bin",
            EditSource::Human,
            vec![EditCommand::RenameBin { bin_id, name }],
        ));
        self.media_menu = None;
    }

    pub(crate) fn remove_bin_action(&mut self, bin_id: MediaBinId) {
        let _ = self.apply_transaction(Transaction::new(
            "Remove bin",
            EditSource::Human,
            vec![EditCommand::RemoveBin { bin_id }],
        ));
        self.media_menu = None;
    }

    pub(crate) fn move_asset_to_bin_action(
        &mut self,
        asset_id: AssetId,
        bin_id: Option<MediaBinId>,
    ) {
        let _ = self.apply_transaction(Transaction::new(
            "Move asset to bin",
            EditSource::Human,
            vec![EditCommand::MoveAssetToBin { asset_id, bin_id }],
        ));
        self.media_menu = None;
    }

    pub(crate) fn handle_relink_pick(
        &mut self,
        generation: u64,
        path: Option<PathBuf>,
    ) -> Task<Message> {
        if generation != self.project_generation {
            return Task::none();
        }
        match path {
            Some(path) => self.begin_relink_path(path),
            None => Task::none(),
        }
    }

    pub(crate) fn begin_relink_path(&mut self, path: PathBuf) -> Task<Message> {
        let generation = self.project_generation;
        let snapshot = std::sync::Arc::clone(&self.snapshot);
        let project_dir = self.project_dir.clone();
        self.media_menu = None;
        Task::perform(
            async move {
                let result = tokio::task::spawn_blocking(move || {
                    plan_relink(snapshot.project(), &path, project_dir.as_deref())
                })
                .await
                .map_err(|error| format!("relink task failed: {error}"))
                .and_then(|result| result);
                Message::RelinkFinished { generation, result }
            },
            |message| message,
        )
    }

    pub(crate) fn handle_relink_finished(
        &mut self,
        generation: u64,
        result: Result<Vec<RelinkTarget>, String>,
    ) -> Task<Message> {
        if generation != self.project_generation {
            return Task::none();
        }
        match result {
            Ok(targets) if !targets.is_empty() => {
                let commands: Vec<EditCommand> = targets
                    .into_iter()
                    .map(|target| EditCommand::RelinkAsset {
                        asset_id: target.asset_id,
                        relative_path: target.relative_path,
                        fallback_absolute_path: target.fallback_absolute_path,
                        metadata: target.metadata,
                    })
                    .collect();
                let count = commands.len();
                match self.apply_transaction(Transaction::new(
                    "Relink Missing Media",
                    EditSource::Human,
                    commands,
                )) {
                    Ok(_) => {
                        self.action_error = None;
                        if matches!(
                            self.notice.as_ref().and_then(|t| t.action.as_ref()),
                            Some(crate::app::toast_queue::ToastAction::RelinkMedia)
                        ) {
                            self.dismiss_toast(self.notice_id);
                        }
                        self.notify_missing_media(Some(count));
                    }
                    Err(error) => {
                        self.record_action_error(format!("Relink failed: {error}"));
                    }
                }
            }
            Ok(_) => {
                self.record_action_error("Relink failed: no matching media files found".to_owned());
            }
            Err(error) => {
                self.record_action_error(format!("Relink failed: {error}"));
            }
        }
        Task::none()
    }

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
            self.owned_compact_button("+ Bin".to_owned(), false, Message::CreateBin),
            self.owned_compact_button(relink_label, missing_count > 0, Message::RelinkMissingMedia),
        ]
        .spacing(3.0 * s)
        .align_y(Alignment::Center)
        .into();
        let header = right_click_area(0.0, header_buttons, |point| {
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
                    self.compact_button("×", false, Message::CancelBinRename),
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
                rows: std::sync::Arc::clone(&rows),
                project: std::sync::Arc::clone(&self.snapshot),
                tokens: &self.tokens,
                selected_asset: self.asset_selection.as_ref(),
                proxy_assets: &self.proxy_assets,
                selected_bin: self.browser.selected_bin_value(),
                renaming_bin: self.bin_rename.as_ref().map(|(id, _)| id),
            };
            let widget = CardListWidget::new(
                model,
                self.browser.cards_handle(),
                std::sync::Arc::clone(&self.snapshot),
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
            iced::widget::canvas(DropTarget::pool(self.browser.drag_handle(), &self.tokens))
                .width(Fill)
                .height(Fill)
        ]
        .into()
    }
}
