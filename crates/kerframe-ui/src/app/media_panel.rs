//! Media Pool bins UI and batch Relink Missing Media with directory-neighbour matching.

use std::path::{Path, PathBuf};

use iced::widget::{button, column, container, row, space, text, text_input};
use iced::{Alignment, Element, Fill, Length, Task};
use kerframe_core::{
    Asset, AssetId, AssetKind, AssetMetadata, EditCommand, EditSource, MediaBinId, Transaction,
};
use kerframe_media::probe_file;

use super::menu::right_click_area;
use super::{App, MediaMenuTarget, Message, RelinkTarget, style};

impl App {
    pub(super) fn create_bin_action(&mut self, parent: Option<MediaBinId>) -> Task<Message> {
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

    pub(super) fn commit_bin_rename(&mut self) {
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

    pub(super) fn remove_bin_action(&mut self, bin_id: MediaBinId) {
        let _ = self.apply_transaction(Transaction::new(
            "Remove bin",
            EditSource::Human,
            vec![EditCommand::RemoveBin { bin_id }],
        ));
        self.media_menu = None;
    }

    pub(super) fn move_asset_to_bin_action(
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

    pub(super) fn begin_relink_dialog(&mut self) -> Task<Message> {
        self.relink_generation = self.relink_generation.wrapping_add(1);
        let generation = self.project_generation;
        let directory = self.project_dir.clone().or_else(|| {
            self.project_path
                .as_ref()
                .and_then(|path| path.parent().map(Path::to_path_buf))
        });
        Task::perform(
            async move {
                let mut dialog = rfd::AsyncFileDialog::new()
                    .add_filter(
                        "Media",
                        &[
                            "mp4", "mov", "mkv", "webm", "avi", "m4v", "mp3", "wav", "flac", "aac",
                            "ogg", "m4a", "png", "jpg", "jpeg", "webp", "bmp", "tif", "tiff",
                            "cube",
                        ],
                    )
                    .set_title("Relink Missing Media");
                if let Some(directory) = directory {
                    dialog = dialog.set_directory(directory);
                }
                let path = dialog
                    .pick_file()
                    .await
                    .map(|handle| handle.path().to_path_buf());
                Message::RelinkPickFinished { generation, path }
            },
            |message| message,
        )
    }

    pub(super) fn handle_relink_pick(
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

    pub(super) fn begin_relink_path(&mut self, path: PathBuf) -> Task<Message> {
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

    pub(super) fn handle_relink_finished(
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
                        self.notify(format!("Relinked {count} asset(s)"), None);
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

    fn owned_compact_button<'a>(
        &'a self,
        label: String,
        active: bool,
        msg: Message,
    ) -> Element<'a, Message> {
        let s = self.tokens.ui_scale;
        button(
            container(
                text(label)
                    .wrapping(text::Wrapping::None)
                    .size(style::FONT_CONTROL * s)
                    .color(self.tokens.ui.text_primary.to_iced()),
            )
            .clip(true)
            .height(Fill)
            .align_y(Alignment::Center),
        )
        .height(Length::Fixed(style::COMPACT_HEIGHT * s))
        .padding([0.0, 5.0 * s])
        .on_press(msg)
        .style(move |_, status| {
            if active {
                style::selected(&self.tokens, status)
            } else {
                super::button_ghost(&self.tokens, status)
            }
        })
        .into()
    }

    pub(super) fn media_panel_body<'a>(&'a self) -> Element<'a, Message> {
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
        body = body.push(header);
        if project.bins.is_empty() && project.assets.is_empty() {
            body = body.push(
                text("Drop media files into the window to import.")
                    .size(style::FONT_HUD * s)
                    .color(self.tokens.ui.text_muted.to_iced()),
            );
        }
        for bin in &project.bins {
            let depth = bin_depth(project, &bin.id);
            let is_renaming = self
                .bin_rename
                .as_ref()
                .is_some_and(|(id, _)| id == &bin.id);
            if is_renaming {
                let value = self
                    .bin_rename
                    .as_ref()
                    .map_or("", |(_, value)| value.as_str());
                let input = text_input("Bin name", value)
                    .size(style::FONT_CONTROL * s)
                    .padding([2.0 * s, 4.0 * s])
                    .on_input(Message::BinRenameInput)
                    .on_submit(Message::CommitBinRename)
                    .style(|_, status| {
                        style::input_text(
                            &self.tokens,
                            matches!(status, text_input::Status::Focused { .. }),
                        )
                    });
                body = body.push(
                    row![
                        space().width(Length::Fixed(depth as f32 * 10.0 * s)),
                        input,
                        self.compact_button("OK", true, Message::CommitBinRename),
                        self.compact_button("×", false, Message::CancelBinRename),
                    ]
                    .spacing(3.0 * s)
                    .align_y(Alignment::Center),
                );
            } else {
                let label = format!("{}{}", "  ".repeat(depth), bin.name);
                let bin_id = bin.id.clone();
                let row =
                    self.owned_compact_button(label, false, Message::SelectBin(bin.id.clone()));
                let row = right_click_area(0.0, row, move |point| {
                    Message::MediaMenu(point, MediaMenuTarget::Bin(bin_id.clone()))
                });
                body = body.push(row);
            }
            for asset_id in &bin.asset_ids {
                if let Some(asset) = project.find_asset(asset_id) {
                    body = body.push(self.asset_row(asset, depth + 1));
                }
            }
        }
        for (asset_id, asset) in &project.assets {
            if project
                .bins
                .iter()
                .any(|bin| bin.asset_ids.contains(asset_id))
            {
                continue;
            }
            body = body.push(self.asset_row(asset, 0));
        }
        // Keep the Media panel scroll-free so the timeline remains the only scrollable in
        // layout probes.
        container(body).width(Fill).padding(8.0 * s).into()
    }

    fn asset_row<'a>(&'a self, asset: &'a Asset, depth: usize) -> Element<'a, Message> {
        let s = self.tokens.ui_scale;
        let name = Path::new(&asset.relative_path)
            .file_name()
            .or_else(|| Path::new(&asset.fallback_absolute_path).file_name())
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| asset.id.to_string());
        let missing = asset.status == kerframe_core::AssetStatus::MissingMedia;
        let selected = self.asset_selection.as_ref() == Some(&asset.id);
        let label = if missing {
            format!("{}{} (missing)", "  ".repeat(depth), name)
        } else {
            format!("{}{}", "  ".repeat(depth), name)
        };
        let color = if missing {
            self.tokens.ui.danger.to_iced()
        } else if selected {
            self.tokens.ui.accent.to_iced()
        } else {
            self.tokens.ui.text_secondary.to_iced()
        };
        let asset_id = asset.id.clone();
        let asset_id_menu = asset.id.clone();
        let row = button(
            container(text(label).size(style::FONT_HUD * s).color(color))
                .height(Fill)
                .align_y(Alignment::Center)
                .padding([0.0, 4.0 * s]),
        )
        .height(Length::Fixed(style::COMPACT_HEIGHT * s))
        .padding([0.0, 2.0 * s])
        .width(Fill)
        .style(|_, status| super::button_ghost(&self.tokens, status))
        .on_press(Message::SelectAsset(asset_id));
        right_click_area(0.0, row, move |point| {
            Message::MediaMenu(point, MediaMenuTarget::Asset(asset_id_menu.clone()))
        })
    }
}

fn bin_depth(project: &kerframe_core::Project, bin_id: &MediaBinId) -> usize {
    let mut depth = 0usize;
    let mut cursor = Some(bin_id);
    while let Some(id) = cursor {
        let Some(bin) = project.bins.iter().find(|bin| &bin.id == id) else {
            break;
        };
        depth += 1;
        cursor = bin.parent_id.as_ref();
        if depth > project.bins.len() {
            break;
        }
    }
    depth.saturating_sub(1)
}

/// Builds a relocation plan for missing assets using the chosen file and its directory.
pub(super) fn plan_relink(
    project: &kerframe_core::Project,
    picked: &Path,
    project_dir: Option<&Path>,
) -> Result<Vec<RelinkTarget>, String> {
    let missing: Vec<&Asset> = project
        .assets
        .values()
        .map(std::sync::Arc::as_ref)
        .filter(|asset| asset.status == kerframe_core::AssetStatus::MissingMedia)
        .collect();
    if missing.is_empty() {
        return Err("no missing media assets".to_owned());
    }
    let picked_name = picked
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    let picked_dir = picked.parent().unwrap_or_else(|| Path::new("."));
    let selected_asset = missing
        .iter()
        .find(|asset| asset_file_name(asset) == picked_name)
        .or_else(|| (missing.len() == 1).then_some(&missing[0]))
        .copied()
        .ok_or_else(|| {
            format!(
                "selected file {} does not match any missing asset filename (rename it to one of the missing files or pick one of them)",
                picked.display()
            )
        })?;
    let selected = Some(selected_asset.id.clone());
    let selected_dir = asset_old_dir(selected_asset);
    let mut targets = Vec::new();
    for asset in &missing {
        let candidate = if Some(&asset.id) == selected.as_ref() {
            picked.to_path_buf()
        } else {
            // Neighbours must come from the same relative/source directory; files with a
            // matching name from other directories are not auto-relinked.
            if asset_old_dir(asset) != selected_dir {
                continue;
            }
            let old_name = asset_file_name(asset);
            if old_name.is_empty() {
                continue;
            }
            let candidate = picked_dir.join(&old_name);
            if candidate.is_file() {
                candidate
            } else {
                continue;
            }
        };
        if !candidate.is_file() {
            if Some(&asset.id) == selected.as_ref() {
                return Err(format!(
                    "selected file does not exist: {}",
                    candidate.display()
                ));
            }
            continue;
        }
        match probe_relink_candidate(&candidate, asset.kind, project_dir) {
            Ok((relative_path, fallback_absolute_path, metadata)) => {
                targets.push(RelinkTarget {
                    asset_id: asset.id.clone(),
                    relative_path,
                    fallback_absolute_path,
                    metadata,
                });
            }
            Err(error) => {
                if Some(&asset.id) == selected.as_ref() {
                    return Err(error);
                }
                tracing::warn!(
                    asset = %asset.id,
                    path = %candidate.display(),
                    %error,
                    "skipping relink candidate that failed validation"
                );
            }
        }
    }
    if targets.is_empty() {
        return Err(format!(
            "no matching media files found in {}",
            picked_dir.display()
        ));
    }
    Ok(targets)
}

fn asset_file_name(asset: &Asset) -> String {
    Path::new(&asset.relative_path)
        .file_name()
        .or_else(|| Path::new(&asset.fallback_absolute_path).file_name())
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn asset_old_dir(asset: &Asset) -> Option<PathBuf> {
    let relative = Path::new(&asset.relative_path);
    if !asset.relative_path.is_empty() {
        return relative.parent().map(|parent| {
            if parent.as_os_str().is_empty() {
                PathBuf::from(".")
            } else {
                parent.to_path_buf()
            }
        });
    }
    Path::new(&asset.fallback_absolute_path)
        .parent()
        .map(Path::to_path_buf)
}

fn absolute_normalized(path: &Path) -> PathBuf {
    std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())
}

fn relative_to_dir(path: &Path, directory: &Path) -> String {
    let absolute = absolute_normalized(path);
    let base = absolute_normalized(directory);
    match absolute.strip_prefix(&base) {
        Ok(relative) => relative.to_string_lossy().replace('\\', "/"),
        Err(_) => String::new(),
    }
}

fn probe_relink_candidate(
    candidate: &Path,
    expected_kind: AssetKind,
    project_dir: Option<&Path>,
) -> Result<(String, String, AssetMetadata), String> {
    let absolute = absolute_normalized(candidate);
    let fallback_absolute_path = absolute.to_string_lossy().into_owned();
    let base_dir = project_dir
        .map(Path::to_path_buf)
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| PathBuf::from("."));
    let relative_path = relative_to_dir(&absolute, &base_dir);
    if expected_kind == AssetKind::Lut {
        let content = std::fs::read_to_string(candidate).map_err(|error| error.to_string())?;
        let valid = content.lines().any(|line| {
            let trimmed = line.trim();
            trimmed
                .strip_prefix("LUT_3D_SIZE")
                .or_else(|| trimmed.strip_prefix("LUT_1D_SIZE"))
                .is_some_and(|value| value.trim().parse::<u32>().is_ok_and(|size| size > 0))
        });
        if !valid {
            return Err("LUT file is missing LUT_3D_SIZE/LUT_1D_SIZE".to_owned());
        }
        return Ok((
            relative_path,
            fallback_absolute_path,
            AssetMetadata::default(),
        ));
    }
    let probe = probe_file(candidate).map_err(|error| error.to_string())?;
    if probe.kind != expected_kind {
        return Err(format!(
            "relink candidate kind {:?} does not match asset kind {:?}",
            probe.kind, expected_kind
        ));
    }
    Ok((relative_path, fallback_absolute_path, probe.metadata))
}
