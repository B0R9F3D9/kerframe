//! Media Pool bins UI, virtualized asset list, cached usage counts and batch Relink.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use iced::widget::{column, container, row, stack, text, text_input};
use iced::{Alignment, Element, Fill, Length, Point, Rectangle, Task};
use kerframe_core::{
    Asset, AssetId, AssetKind, AssetMetadata, EditCommand, EditSource, MediaBinId, Project,
    Transaction,
};
use kerframe_media::probe_file;

use super::browser::CardRef;
use super::browser::list::{CardListModel, CardListWidget, DragPayload, DropTarget};
use super::menu::right_click_area;
use super::{App, MediaMenuTarget, Message, RelinkTarget, style};
use crate::fonts;
use crate::theme::ThemeTokens;

#[derive(Default)]
pub(super) struct MediaListCache {
    identity: u64,
    revision: u64,
    search: String,
    grid: bool,
    selected_bin: Option<MediaBinId>,
    rows: std::sync::Arc<MediaRows>,
}

pub(super) struct MediaRows {
    pub epoch: u64,
    pub content_revision: u64,
    pub grid: bool,
    pub rows: Vec<MediaRow>,
    pub tops: Vec<f32>,
    pub total_height_logical: f32,
    pub usage: std::collections::BTreeMap<AssetId, u32>,
}

pub(super) struct MediaRow {
    pub kind: MediaRowKind,
    pub height_logical: f32,
    pub cells: Vec<MediaCell>,
    pub depth: usize,
}

pub(super) enum MediaRowKind {
    Bin { id: MediaBinId, name: String },
    Assets,
}

#[derive(Clone)]
pub(super) enum MediaCell {
    Bin(MediaBinId),
    Asset(AssetId),
}

impl Default for MediaRows {
    fn default() -> Self {
        Self {
            epoch: 0,
            content_revision: u64::MAX,
            grid: false,
            rows: Vec::new(),
            tops: Vec::new(),
            total_height_logical: 0.0,
            usage: std::collections::BTreeMap::new(),
        }
    }
}

fn hash_epoch(identity: u64, search: &str, grid: bool, bin: Option<&MediaBinId>) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64 ^ identity;
    for byte in search.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash ^= u64::from(grid);
    hash = hash.wrapping_mul(0x0100_0000_01b3);
    if let Some(bin) = bin {
        for byte in bin.as_str().as_bytes() {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
    }
    hash
}

impl MediaListCache {
    pub(super) fn rows(
        &mut self,
        snapshot: &std::sync::Arc<kerframe_core::ProjectSnapshot>,
        search: &str,
        grid: bool,
        selected_bin: Option<&MediaBinId>,
    ) -> std::sync::Arc<MediaRows> {
        let project = snapshot.project();
        if self.identity == snapshot.identity()
            && self.revision == snapshot.revision()
            && self.search == search
            && self.grid == grid
            && self.selected_bin.as_ref() == selected_bin
        {
            return std::sync::Arc::clone(&self.rows);
        }
        let rows = std::sync::Arc::new(build_media_rows(
            project,
            snapshot.identity(),
            snapshot.revision(),
            search,
            grid,
            selected_bin,
        ));
        self.identity = snapshot.identity();
        self.revision = snapshot.revision();
        self.search = search.to_owned();
        self.grid = grid;
        self.selected_bin = selected_bin.cloned();
        self.rows = rows;
        std::sync::Arc::clone(&self.rows)
    }
}

fn bin_subtree(project: &Project, root: &MediaBinId) -> BTreeSet<MediaBinId> {
    let mut selected = BTreeSet::new();
    selected.insert(root.clone());
    let mut changed = true;
    while changed {
        changed = false;
        for bin in &project.bins {
            if let Some(parent) = &bin.parent_id
                && selected.contains(parent)
                && selected.insert(bin.id.clone())
            {
                changed = true;
            }
        }
    }
    selected
}

fn asset_matches(asset: &Asset, query_lower: &str) -> bool {
    if query_lower.is_empty() {
        return true;
    }
    let name = asset_display_name(asset).to_lowercase();
    name.contains(query_lower)
}

fn asset_display_name(asset: &Asset) -> String {
    Path::new(&asset.relative_path)
        .file_name()
        .or_else(|| Path::new(&asset.fallback_absolute_path).file_name())
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| asset.id.to_string())
}

fn push_asset_rows(
    rows: &mut Vec<MediaRow>,
    assets: &[AssetId],
    project: &Project,
    search_lower: &str,
    grid: bool,
) {
    let filtered: Vec<&Asset> = assets
        .iter()
        .filter_map(|id| project.find_asset(id))
        .filter(|asset| asset_matches(asset, search_lower))
        .collect();
    if grid {
        for chunk in filtered.chunks(2) {
            rows.push(MediaRow {
                kind: MediaRowKind::Assets,
                height_logical: 100.0,
                cells: chunk
                    .iter()
                    .map(|asset| MediaCell::Asset(asset.id.clone()))
                    .collect(),
                depth: 0,
            });
        }
    } else {
        for asset in filtered {
            rows.push(MediaRow {
                kind: MediaRowKind::Assets,
                height_logical: 36.0,
                cells: vec![MediaCell::Asset(asset.id.clone())],
                depth: 0,
            });
        }
    }
}

fn build_media_rows(
    project: &Project,
    identity: u64,
    revision: u64,
    search: &str,
    grid: bool,
    selected_bin: Option<&MediaBinId>,
) -> MediaRows {
    let search_lower = search.to_lowercase();
    let mut usage: std::collections::BTreeMap<AssetId, u32> = std::collections::BTreeMap::new();
    for track in &project.timeline.tracks {
        for clip in &track.clips {
            if let Some(asset_id) = clip.asset_id() {
                *usage.entry(asset_id.clone()).or_default() += 1;
            }
        }
    }
    let subtree: Option<BTreeSet<MediaBinId>> = selected_bin.map(|bin| bin_subtree(project, bin));
    let mut rows: Vec<MediaRow> = Vec::new();
    let mut grouped: BTreeSet<AssetId> = BTreeSet::new();
    for bin in &project.bins {
        if let Some(subtree) = &subtree
            && !subtree.contains(&bin.id)
        {
            for id in &bin.asset_ids {
                grouped.insert(id.clone());
            }
            continue;
        }
        let matching_assets: Vec<AssetId> = bin
            .asset_ids
            .iter()
            .filter(|id| {
                project
                    .find_asset(id)
                    .is_some_and(|asset| asset_matches(asset, &search_lower))
            })
            .cloned()
            .collect();
        let bin_matches =
            search_lower.is_empty() || bin.name.to_lowercase().contains(&search_lower);
        if !bin_matches && matching_assets.is_empty() {
            grouped.extend(bin.asset_ids.iter().cloned());
            continue;
        }
        let depth = bin_depth(project, &bin.id);
        rows.push(MediaRow {
            kind: MediaRowKind::Bin {
                id: bin.id.clone(),
                name: bin.name.clone(),
            },
            height_logical: 24.0,
            cells: vec![MediaCell::Bin(bin.id.clone())],
            depth,
        });
        grouped.extend(bin.asset_ids.iter().cloned());
        push_asset_rows(&mut rows, &matching_assets, project, &search_lower, grid);
    }
    if subtree.is_none() {
        let ungrouped: Vec<AssetId> = project
            .assets
            .values()
            .filter(|asset| !grouped.contains(&asset.id))
            .map(|asset| asset.id.clone())
            .collect();
        push_asset_rows(&mut rows, &ungrouped, project, &search_lower, grid);
    }
    let mut tops = Vec::with_capacity(rows.len());
    let mut total = 0.0f32;
    for row in &rows {
        tops.push(total);
        total += row.height_logical;
    }
    MediaRows {
        epoch: hash_epoch(identity, search, grid, selected_bin),
        content_revision: revision,
        grid,
        rows,
        tops,
        total_height_logical: total,
        usage,
    }
}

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

    pub(super) fn owned_compact_button<'a>(
        &'a self,
        label: String,
        active: bool,
        msg: Message,
    ) -> Element<'a, Message> {
        let s = self.tokens.ui_scale;
        iced::widget::button(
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
        let rows = self.browser.media_cache.borrow_mut().rows(
            &self.snapshot,
            &self.browser.search,
            self.browser.grid,
            self.browser.selected_bin.as_ref(),
        );
        let mut body: iced::widget::Column<'a, Message> = column![].spacing(2.0 * s);
        use super::browser::Event;
        body = body.push(header).push(
            row![
                text_input("Search", &self.browser.search)
                    .on_input(|q| Message::Browser(Event::Search(q)))
                    .size(style::FONT_CONTROL * s)
                    .style(move |_, status| style::input_text(
                        &self.tokens,
                        matches!(status, text_input::Status::Focused { .. })
                    )),
                self.compact_button(
                    "Grid",
                    self.browser.grid,
                    Message::Browser(Event::Grid(true))
                ),
                self.compact_button(
                    "List",
                    !self.browser.grid,
                    Message::Browser(Event::Grid(false))
                )
            ]
            .spacing(2.0 * s)
            .align_y(Alignment::Center),
        );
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
        let model = MediaListModel {
            rows: std::sync::Arc::clone(&rows),
            project: std::sync::Arc::clone(&self.snapshot),
            tokens: &self.tokens,
            selected_asset: self.asset_selection.as_ref(),
            proxy_assets: &self.proxy_assets,
            selected_bin: self.browser.selected_bin.as_ref(),
            renaming_bin: self.bin_rename.as_ref().map(|(id, _)| id),
        };
        let widget = CardListWidget::new(
            model,
            std::sync::Arc::clone(&self.browser.cards),
            std::sync::Arc::clone(&self.snapshot),
            self.project_dir.clone(),
            std::sync::Arc::clone(&self.browser.drag),
        );
        body = body.push(widget);
        let content: Element<'a, Message> = container(body)
            .width(Fill)
            .height(Fill)
            .padding(6.0 * s)
            .into();
        stack![
            content,
            iced::widget::canvas(DropTarget(self, true))
                .width(Fill)
                .height(Fill)
        ]
        .into()
    }
}

struct MediaListModel<'a> {
    rows: std::sync::Arc<MediaRows>,
    project: std::sync::Arc<kerframe_core::ProjectSnapshot>,
    tokens: &'a ThemeTokens,
    selected_asset: Option<&'a AssetId>,
    proxy_assets: &'a BTreeSet<AssetId>,
    selected_bin: Option<&'a MediaBinId>,
    renaming_bin: Option<&'a MediaBinId>,
}

impl MediaListModel<'_> {
    fn theme_fingerprint(&self) -> u64 {
        let ui = &self.tokens.ui;
        let mut hash = self.tokens.ui_scale.to_bits() as u64;
        for color in [
            ui.bg_panel,
            ui.bg_surface,
            ui.bg_hover,
            ui.bg_base,
            ui.accent,
            ui.text_primary,
            ui.text_secondary,
            ui.text_muted,
            ui.danger,
            ui.border_subtle,
            ui.border_strong,
        ] {
            let packed = (u32::from(color.r) << 24)
                | (u32::from(color.g) << 16)
                | (u32::from(color.b) << 8)
                | u32::from(color.a);
            hash = hash.rotate_left(7) ^ u64::from(packed);
        }
        hash
    }
}

impl CardListModel for MediaListModel<'_> {
    fn scroll_epoch(&self) -> u64 {
        self.rows.epoch
    }

    fn content_revision(&self) -> u64 {
        self.rows.content_revision
    }

    fn draw_revision(&self) -> u64 {
        let mut hash =
            self.rows.epoch ^ self.rows.content_revision.rotate_left(17) ^ self.theme_fingerprint();
        if let Some(asset) = self.selected_asset {
            for byte in asset.as_str().as_bytes() {
                hash = (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3);
            }
        }
        if let Some(bin) = self.selected_bin {
            for byte in bin.as_str().as_bytes() {
                hash = (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3);
            }
        }
        if let Some(bin) = self.renaming_bin {
            for byte in bin.as_str().as_bytes() {
                hash = (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3);
            }
        }
        for asset in self.proxy_assets {
            for byte in asset.as_str().as_bytes() {
                hash = (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3);
            }
        }
        hash
    }

    fn row_count(&self) -> usize {
        self.rows.rows.len()
    }

    fn row_top(&self, row: usize) -> f32 {
        self.rows.tops.get(row).copied().unwrap_or(0.0) * self.tokens.ui_scale
    }

    fn row_height(&self, row: usize) -> f32 {
        self.rows
            .rows
            .get(row)
            .map_or(0.0, |row| row.height_logical * self.tokens.ui_scale)
    }

    fn total_height(&self) -> f32 {
        self.rows.total_height_logical * self.tokens.ui_scale
    }

    fn row_at(&self, y: f32) -> Option<usize> {
        if y < 0.0 || self.rows.rows.is_empty() {
            return None;
        }
        let logical = y / self.tokens.ui_scale.max(0.01);
        let index = self
            .rows
            .tops
            .partition_point(|top| *top <= logical)
            .saturating_sub(1);
        let row = self.rows.rows.get(index)?;
        (logical < self.rows.tops[index] + row.height_logical).then_some(index)
    }

    fn cell_count(&self, row: usize) -> usize {
        self.rows.rows.get(row).map_or(0, |row| row.cells.len())
    }

    fn cell_at(&self, row: usize, x: f32, width: f32) -> Option<(usize, Rectangle)> {
        let row = self.rows.rows.get(row)?;
        let count = row.cells.len();
        if count == 0 {
            return None;
        }
        let s = self.tokens.ui_scale;
        let height = row.height_logical * s;
        let full_width = matches!(row.kind, MediaRowKind::Bin { .. }) || !self.rows.grid;
        if full_width {
            return Some((
                0,
                Rectangle {
                    x: 0.0,
                    y: 0.0,
                    width,
                    height,
                },
            ));
        }
        let columns = if self.rows.grid { 2 } else { count };
        let gap = 4.0 * s;
        let cell_width = (width - gap * (columns as f32 - 1.0)) / columns as f32;
        let mut index = (x / (cell_width + gap)).floor();
        if !index.is_finite() || index < 0.0 {
            index = 0.0;
        }
        let index = (index as usize).min(columns - 1);
        let cell_x = index as f32 * (cell_width + gap);
        (index < count && x >= cell_x && x <= cell_x + cell_width).then_some((
            index,
            Rectangle {
                x: cell_x,
                y: 0.0,
                width: cell_width,
                height,
            },
        ))
    }

    fn cell_visual(&self, row: usize, col: usize) -> bool {
        let Some(cell) = self.rows.rows.get(row).and_then(|row| row.cells.get(col)) else {
            return false;
        };
        let MediaCell::Asset(id) = cell else {
            return false;
        };
        self.project
            .project()
            .find_asset(id)
            .is_some_and(|asset| asset.kind.is_visual())
    }

    fn cell_ref(&self, row: usize, col: usize) -> Option<CardRef> {
        let cell = self.rows.rows.get(row)?.cells.get(col)?;
        let MediaCell::Asset(id) = cell else {
            return None;
        };
        let asset = self.project.project().find_asset(id)?;
        Some(CardRef::Media {
            asset_id: id.clone(),
            visual: asset.kind.is_visual(),
            duration_us: asset.metadata.duration_us.max(0),
        })
    }

    fn thumb_rect(&self, row: usize, col: usize, width: f32) -> Option<Rectangle> {
        if !self.cell_visual(row, col) {
            return None;
        }
        let row_data = self.rows.rows.get(row)?;
        let count = row_data.cells.len().max(1);
        let s = self.tokens.ui_scale;
        if !self.rows.grid && count == 1 {
            return Some(Rectangle {
                x: 4.0 * s,
                y: 2.0 * s,
                width: 56.0 * s,
                height: 31.5 * s,
            });
        }
        let columns = 2.0f32;
        let gap = 4.0 * s;
        let cell_width = (width - gap * (columns - 1.0)) / columns;
        let x = col as f32 * (cell_width + gap);
        Some(Rectangle {
            x: x + 2.0 * s,
            y: 2.0 * s,
            width: (cell_width - 4.0 * s).max(1.0),
            height: 72.0 * s,
        })
    }

    fn draw_row(
        &self,
        frame: &mut iced::widget::canvas::Frame,
        row_index: usize,
        row_top: f32,
        width: f32,
        hover: Option<(usize, u8)>,
    ) {
        let Some(row) = self.rows.rows.get(row_index) else {
            return;
        };
        let s = self.tokens.ui_scale;
        let height = row.height_logical * s;
        match &row.kind {
            MediaRowKind::Bin { id, name } => {
                let selected = self.selected_bin == Some(id);
                if selected {
                    frame.fill_rectangle(
                        Point::new(0.0, row_top),
                        iced::Size::new(width, height),
                        self.tokens.ui.bg_hover.to_iced(),
                    );
                }
                let renaming = self.renaming_bin == Some(id);
                if !renaming {
                    let indent = row.depth as f32 * 10.0 * s;
                    let label = if row.cells.is_empty() {
                        format!("  {name}")
                    } else {
                        format!("▸ {name}")
                    };
                    super::browser::list::draw_text_line(
                        frame,
                        &label,
                        Point::new(6.0 * s + indent, row_top + 5.0 * s),
                        width - indent - 12.0 * s,
                        style::FONT_HUD * s,
                        fonts::GEIST,
                        if selected {
                            self.tokens.ui.accent.to_iced()
                        } else {
                            self.tokens.ui.text_primary.to_iced()
                        },
                    );
                }
            }
            MediaRowKind::Assets => {
                for (col, cell) in row.cells.iter().enumerate() {
                    let MediaCell::Asset(id) = cell else {
                        continue;
                    };
                    let Some((_, rect)) = self.cell_at(row_index, 0.0, width) else {
                        continue;
                    };
                    let cell_width = if self.rows.grid { rect.width } else { width };
                    let gap = 4.0 * s;
                    let x = col as f32 * (cell_width + gap);
                    if let Some(asset) = self.project.project().find_asset(id) {
                        let selected = self.selected_asset == Some(id);
                        let hovered = hover.is_some_and(|(hover_col, _)| hover_col == col);
                        if selected {
                            frame.fill_rectangle(
                                Point::new(x, row_top),
                                iced::Size::new(cell_width, height),
                                self.tokens.ui.bg_hover.to_iced(),
                            );
                        } else if hovered {
                            frame.fill_rectangle(
                                Point::new(x, row_top),
                                iced::Size::new(cell_width, height),
                                self.tokens.ui.bg_surface.to_iced(),
                            );
                        }
                        let missing = asset.status == kerframe_core::AssetStatus::MissingMedia;
                        let color = if missing {
                            self.tokens.ui.danger.to_iced()
                        } else if selected {
                            self.tokens.ui.accent.to_iced()
                        } else {
                            self.tokens.ui.text_secondary.to_iced()
                        };
                        let name = asset_display_name(asset);
                        let count = self.rows.usage.get(id).copied().unwrap_or(0);
                        let proxy = if self.proxy_assets.contains(id) {
                            " Proxy"
                        } else {
                            ""
                        };
                        let vfr = if asset.metadata.is_vfr { " VFR" } else { "" };
                        let grid = row.height_logical > 50.0;
                        if grid {
                            if let Some(thumb) = self.thumb_rect(row_index, col, width) {
                                frame.fill_rectangle(
                                    Point::new(thumb.x, row_top + thumb.y),
                                    iced::Size::new(thumb.width, thumb.height),
                                    self.tokens.ui.bg_base.to_iced(),
                                );
                                frame.stroke_rectangle(
                                    Point::new(thumb.x, row_top + thumb.y),
                                    iced::Size::new(thumb.width, thumb.height),
                                    iced::widget::canvas::Stroke::default()
                                        .with_color(self.tokens.ui.border_subtle.to_iced())
                                        .with_width(self.tokens.metrics.border_width),
                                );
                                super::browser::list::draw_text_line(
                                    frame,
                                    "◇",
                                    Point::new(
                                        thumb.x + thumb.width * 0.5 - 4.0 * s,
                                        row_top + thumb.y + thumb.height * 0.5 - 6.0 * s,
                                    ),
                                    thumb.width,
                                    style::FONT_HUD * s,
                                    fonts::GEIST,
                                    self.tokens.ui.text_muted.to_iced(),
                                );
                            }
                            super::browser::list::draw_text_line(
                                frame,
                                &format!(
                                    "{name} ×{count}{proxy}{vfr}{}",
                                    if missing { " (missing)" } else { "" }
                                ),
                                Point::new(x + 4.0 * s, row_top + 75.0 * s),
                                cell_width - 8.0 * s,
                                style::FONT_HUD * s,
                                fonts::GEIST,
                                color,
                            );
                        } else {
                            if let Some(thumb) = self.thumb_rect(row_index, col, width) {
                                frame.fill_rectangle(
                                    Point::new(thumb.x, row_top + thumb.y),
                                    iced::Size::new(thumb.width, thumb.height),
                                    self.tokens.ui.bg_base.to_iced(),
                                );
                                frame.stroke_rectangle(
                                    Point::new(thumb.x, row_top + thumb.y),
                                    iced::Size::new(thumb.width, thumb.height),
                                    iced::widget::canvas::Stroke::default()
                                        .with_color(self.tokens.ui.border_subtle.to_iced())
                                        .with_width(self.tokens.metrics.border_width),
                                );
                                super::browser::list::draw_text_line(
                                    frame,
                                    "◇",
                                    Point::new(thumb.x + 22.0 * s, row_top + 10.0 * s),
                                    thumb.width,
                                    style::FONT_HUD * s,
                                    fonts::GEIST,
                                    self.tokens.ui.text_muted.to_iced(),
                                );
                            }
                            super::browser::list::draw_text_line(
                                frame,
                                &format!(
                                    "{name} ×{count}{proxy}{vfr}{}",
                                    if missing { " (missing)" } else { "" }
                                ),
                                Point::new(x + 66.0 * s, row_top + 4.0 * s),
                                cell_width - 70.0 * s,
                                style::FONT_HUD * s,
                                fonts::GEIST,
                                color,
                            );
                            let ext = Path::new(&name)
                                .extension()
                                .unwrap_or_default()
                                .to_string_lossy();
                            let fps = asset
                                .metadata
                                .fps
                                .map(|f| format!("{:.2} fps", f.as_f64()))
                                .unwrap_or_default();
                            super::browser::list::draw_text_line(
                                frame,
                                &format!(
                                    "{} {} {} {:.2}s",
                                    ext,
                                    asset.metadata.video_codec.as_deref().unwrap_or_default(),
                                    fps,
                                    asset.metadata.duration_us as f64 / 1e6
                                ),
                                Point::new(x + 66.0 * s, row_top + 18.0 * s),
                                cell_width - 70.0 * s,
                                style::FONT_HUD * s,
                                fonts::GEIST_MONO,
                                color,
                            );
                        }
                    }
                }
            }
        }
    }

    fn activate(&self, row: usize, col: usize, double: bool, _point: Point) -> Option<Message> {
        let cell = self.rows.rows.get(row)?.cells.get(col)?;
        match cell {
            MediaCell::Bin(id) => (!double).then(|| Message::SelectBin(id.clone())),
            MediaCell::Asset(id) => Some(if double {
                Message::OpenAssetSource(id.clone())
            } else {
                Message::SelectAsset(id.clone())
            }),
        }
    }

    fn right_click(&self, row: usize, col: usize, point: Point) -> Option<Message> {
        let cell = self.rows.rows.get(row)?.cells.get(col)?;
        let target = match cell {
            MediaCell::Bin(id) => MediaMenuTarget::Bin(id.clone()),
            MediaCell::Asset(id) => MediaMenuTarget::Asset(id.clone()),
        };
        Some(Message::MediaMenu(point, target))
    }

    fn empty_right_click(&self, point: Point) -> Option<Message> {
        Some(Message::MediaMenu(point, MediaMenuTarget::Empty))
    }

    fn drag(&self, row: usize, col: usize) -> Option<DragPayload> {
        let cell = self.rows.rows.get(row)?.cells.get(col)?;
        match cell {
            MediaCell::Asset(id) => Some(DragPayload::Asset(id.clone())),
            MediaCell::Bin(_) => None,
        }
    }

    fn scroll_background(&self) -> iced::Color {
        self.tokens.ui.bg_panel.to_iced()
    }

    fn scroll_bar_color(&self) -> iced::Color {
        self.tokens.ui.border_strong.to_iced()
    }
}

fn bin_depth(project: &Project, bin_id: &MediaBinId) -> usize {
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
    project: &Project,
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::tests::test_app_with_project;

    #[test]
    fn grid_bin_rows_accept_clicks_across_full_width() -> Result<(), Box<dyn std::error::Error>> {
        let mut app =
            test_app_with_project(Project::new(kerframe_core::CanvasSettings::default()))?;
        let _ = app.apply_transaction(Transaction::new(
            "Create bin",
            EditSource::Human,
            vec![EditCommand::CreateBin {
                bin_id: MediaBinId::from("bin"),
                name: "Bin".to_owned(),
                parent_id: None,
            }],
        ));
        let rows = app
            .browser
            .media_cache
            .borrow_mut()
            .rows(&app.snapshot, "", true, None);
        let model = MediaListModel {
            rows: std::sync::Arc::clone(&rows),
            project: std::sync::Arc::clone(&app.snapshot),
            tokens: &app.tokens,
            selected_asset: None,
            proxy_assets: &app.proxy_assets,
            selected_bin: None,
            renaming_bin: None,
        };
        let row = rows
            .rows
            .iter()
            .position(|row| matches!(row.kind, MediaRowKind::Bin { .. }))
            .ok_or("missing bin row")?;
        let (col, rect) = model
            .cell_at(row, 180.0, 240.0)
            .ok_or("right half of bin row must be clickable")?;
        assert_eq!(col, 0);
        assert_eq!(rect.width, 240.0);
        Ok(())
    }
}
