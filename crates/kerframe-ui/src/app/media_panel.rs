//! Media Pool bins UI, virtualized asset list, cached usage counts and batch Relink.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use iced::widget::{button, column, container, row, stack, text, text_input};
use iced::{Alignment, Element, Fill, Length, Point, Rectangle, Task};
use kerframe_core::{
    Asset, AssetId, AssetKind, AssetMetadata, EditCommand, EditSource, MediaBinId, Project,
    Transaction,
};
use kerframe_media::probe_file;

use super::browser::list::{CardListModel, CardListWidget, DragPayload, DropTarget};
use super::browser::{CardRef, ViewMode};
use super::menu::right_click_area;
use super::{App, MediaMenuTarget, Message, RelinkTarget, style};
use crate::fonts;
use crate::theme::ThemeTokens;

pub(super) const MEDIA_TABLE_COLUMNS: [(f32, &str); 5] = [
    (0.34, "Name"),
    (0.19, "Size"),
    (0.15, "Type"),
    (0.18, "Duration"),
    (0.14, "Used"),
];

#[derive(Default)]
pub(super) struct MediaListCache {
    identity: u64,
    revision: u64,
    search: String,
    view: ViewMode,
    sort: usize,
    reverse: bool,
    columns: usize,
    selected_bin: Option<MediaBinId>,
    dir: Option<PathBuf>,
    stats_revision: u64,
    rows: std::sync::Arc<MediaRows>,
}

pub(super) struct MediaRows {
    pub epoch: u64,
    pub content_revision: u64,
    pub view: ViewMode,
    pub columns: usize,
    pub stats: BTreeMap<AssetId, (u64, i64)>,

    pub rows: Vec<MediaRow>,
    pub tops: Vec<f32>,
    pub before: Vec<usize>,
    pub usage: BTreeMap<AssetId, u32>,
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
            view: ViewMode::List,
            columns: 2,
            stats: BTreeMap::new(),
            rows: Vec::new(),
            tops: Vec::new(),
            before: Vec::new(),
            usage: BTreeMap::new(),
        }
    }
}

fn hash_epoch(
    identity: u64,
    search: &str,
    view: ViewMode,
    sort: usize,
    reverse: bool,
    bin: Option<&MediaBinId>,
) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64 ^ identity;
    for byte in search.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash ^= u64::from(view as u8);
    hash = hash.wrapping_mul(0x0100_0000_01b3);
    hash ^= sort as u64;
    hash = hash.wrapping_mul(0x0100_0000_01b3);
    hash ^= u64::from(reverse);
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
        view: ViewMode,
        columns: usize,
        sort: usize,
        reverse: bool,
        selected_bin: Option<&MediaBinId>,
        dir: Option<&Path>,
        cards: &super::browser::BrowserCardsService,
        media_stats: &BTreeMap<AssetId, (u64, i64)>,
        stats_revision: u64,
    ) -> std::sync::Arc<MediaRows> {
        let project = snapshot.project();
        if self.identity == snapshot.identity()
            && self.revision == snapshot.revision()
            && self.search == search
            && self.view == view
            && self.columns == columns
            && self.sort == sort
            && self.reverse == reverse
            && self.selected_bin.as_ref() == selected_bin
            && self.dir.as_deref() == dir
            && self.stats_revision == stats_revision
        {
            return std::sync::Arc::clone(&self.rows);
        }
        let mut stats = media_stats.clone();
        for asset in project.assets.values() {
            if stats.contains_key(&asset.id) {
                continue;
            }
            let path = super::browser::list::asset_path(asset, dir);
            if let Some(value) = cards.details(&path).and_then(|details| details.stats) {
                stats.insert(asset.id.clone(), value);
            }
        }
        let rows = std::sync::Arc::new(build_media_rows(
            project,
            snapshot.identity(),
            snapshot.revision(),
            search,
            view,
            columns,
            sort,
            reverse,
            selected_bin,
            stats,
        ));
        self.identity = snapshot.identity();
        self.revision = snapshot.revision();
        self.search = search.to_owned();
        self.view = view;
        self.columns = columns;
        self.sort = sort;
        self.reverse = reverse;
        self.selected_bin = selected_bin.cloned();
        self.dir = dir.map(Path::to_path_buf);
        self.stats_revision = stats_revision;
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

fn asset_kind_label(kind: AssetKind) -> &'static str {
    match kind {
        AssetKind::Video => "Video",
        AssetKind::Audio => "Audio",
        AssetKind::Image => "Image",
        AssetKind::ImageSequence => "Image Seq",
        AssetKind::Lut => "LUT",
    }
}

pub(super) fn collect_media_stats(
    project: &Project,
    dir: Option<&Path>,
) -> BTreeMap<AssetId, (u64, i64)> {
    project
        .assets
        .values()
        .filter_map(|asset| {
            let path = super::browser::list::asset_path(asset, dir);
            let metadata = std::fs::metadata(path).ok()?;
            let mtime = metadata
                .modified()
                .ok()
                .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |time| time.as_secs() as i64);
            Some((asset.id.clone(), (metadata.len(), mtime)))
        })
        .collect()
}

impl App {
    pub(super) fn media_stats_task(&mut self) -> Task<Message> {
        self.browser.media_stats_generation =
            self.browser.media_stats_generation.wrapping_add(1).max(1);
        let generation = self.browser.media_stats_generation;
        let snapshot = std::sync::Arc::clone(&self.snapshot);
        let dir = self.project_dir.clone();
        Task::perform(
            async move {
                tokio::task::spawn_blocking(move || {
                    collect_media_stats(snapshot.project(), dir.as_deref())
                })
                .await
                .ok()
            },
            move |stats| {
                Message::Browser(super::browser::Event::MediaStats(
                    generation,
                    stats.unwrap_or_default(),
                ))
            },
        )
    }
}

fn compare_assets(
    left: &Asset,
    right: &Asset,
    sort: usize,
    stats: &BTreeMap<AssetId, (u64, i64)>,
    usage: &BTreeMap<AssetId, u32>,
) -> Ordering {
    let primary = match sort {
        0 => asset_display_name(left)
            .to_lowercase()
            .cmp(&asset_display_name(right).to_lowercase()),
        1 => stats
            .get(&left.id)
            .map_or(0, |value| value.0)
            .cmp(&stats.get(&right.id).map_or(0, |value| value.0)),
        2 => asset_kind_label(left.kind).cmp(asset_kind_label(right.kind)),
        3 => left.metadata.duration_us.cmp(&right.metadata.duration_us),
        4 => usage
            .get(&left.id)
            .copied()
            .unwrap_or(0)
            .cmp(&usage.get(&right.id).copied().unwrap_or(0)),
        _ => Ordering::Equal,
    };
    primary
        .then_with(|| {
            asset_display_name(left)
                .to_lowercase()
                .cmp(&asset_display_name(right).to_lowercase())
        })
        .then_with(|| left.id.as_str().cmp(right.id.as_str()))
}

fn push_asset_rows(
    rows: &mut Vec<MediaRow>,
    assets: &[AssetId],
    project: &Project,
    search_lower: &str,
    view: ViewMode,
    columns: usize,
    sort: usize,
    reverse: bool,
    stats: &BTreeMap<AssetId, (u64, i64)>,
    usage: &BTreeMap<AssetId, u32>,
) {
    let mut filtered: Vec<&Asset> = assets
        .iter()
        .filter_map(|id| project.find_asset(id))
        .filter(|asset| asset_matches(asset, search_lower))
        .collect();
    if view == ViewMode::Table {
        filtered.sort_by(|left, right| {
            let order = compare_assets(left, right, sort, stats, usage);
            if reverse { order.reverse() } else { order }
        });
    }
    match view {
        ViewMode::Grid => {
            for chunk in filtered.chunks(columns.max(1)) {
                rows.push(MediaRow {
                    kind: MediaRowKind::Assets,
                    height_logical: 26.0,
                    cells: chunk
                        .iter()
                        .map(|asset| MediaCell::Asset(asset.id.clone()))
                        .collect(),
                    depth: 0,
                });
            }
        }
        ViewMode::List => {
            for asset in filtered {
                rows.push(MediaRow {
                    kind: MediaRowKind::Assets,
                    height_logical: 36.0,
                    cells: vec![MediaCell::Asset(asset.id.clone())],
                    depth: 0,
                });
            }
        }
        ViewMode::Table => {
            for asset in filtered {
                rows.push(MediaRow {
                    kind: MediaRowKind::Assets,
                    height_logical: 24.0,
                    cells: vec![MediaCell::Asset(asset.id.clone())],
                    depth: 0,
                });
            }
        }
    }
}

fn build_media_rows(
    project: &Project,
    identity: u64,
    revision: u64,
    search: &str,
    view: ViewMode,
    columns: usize,
    sort: usize,
    reverse: bool,
    selected_bin: Option<&MediaBinId>,
    stats: BTreeMap<AssetId, (u64, i64)>,
) -> MediaRows {
    let search_lower = search.to_lowercase();
    let mut usage: BTreeMap<AssetId, u32> = BTreeMap::new();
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
        push_asset_rows(
            &mut rows,
            &matching_assets,
            project,
            &search_lower,
            view,
            columns,
            sort,
            reverse,
            &stats,
            &usage,
        );
    }
    if subtree.is_none() {
        let ungrouped: Vec<AssetId> = project
            .assets
            .values()
            .filter(|asset| !grouped.contains(&asset.id))
            .map(|asset| asset.id.clone())
            .collect();
        push_asset_rows(
            &mut rows,
            &ungrouped,
            project,
            &search_lower,
            view,
            columns,
            sort,
            reverse,
            &stats,
            &usage,
        );
    }
    let mut tops = Vec::with_capacity(rows.len());
    let mut total = 0.0f32;
    let mut before = Vec::new();
    let mut count = 0;
    for row in &rows {
        before.push(count);
        if view == ViewMode::Grid && matches!(row.kind, MediaRowKind::Assets) {
            count += 1;
        }
        tops.push(total);
        total += row.height_logical;
    }
    before.push(count);
    tops.push(total);
    MediaRows {
        before,
        epoch: hash_epoch(identity, "", view, sort, reverse, selected_bin),
        content_revision: revision
            ^ hash_epoch(identity, search, view, sort, reverse, selected_bin),
        view,
        columns,
        stats,
        rows,
        tops,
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

    fn media_table_header(&self) -> Element<'_, Message> {
        let scale = self.tokens.ui_scale;
        let active = self.browser.media_sort;
        let reverse = self.browser.media_reverse;
        let mut header = row![].spacing(0.0);
        for (index, (portion, label)) in MEDIA_TABLE_COLUMNS.into_iter().enumerate() {
            let text_label = if active == index {
                format!("{label} {}", if reverse { "▼" } else { "▲" })
            } else {
                label.to_owned()
            };
            let color = if active == index {
                self.tokens.ui.text_primary
            } else {
                self.tokens.ui.text_muted
            };
            header = header.push(
                button(text(text_label).size(10.0 * scale).color(color.to_iced()))
                    .padding([2.0 * scale, 4.0 * scale])
                    .width(Length::FillPortion((portion * 100.0).round() as u16))
                    .style(move |_, status| super::button_ghost(&self.tokens, status))
                    .on_press(Message::Browser(super::browser::Event::MediaSort(index))),
            );
        }
        header.into()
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
        body = body
            .push(header)
            .push(self.list_tools(&self.browser.search, true))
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
            let rows = self.browser.media_cache.borrow_mut().rows(
                &self.snapshot,
                &self.browser.search,
                self.browser.media_view,
                self.layout.grid_columns.clamp(2, 5) as usize,
                self.browser.media_sort,
                self.browser.media_reverse,
                self.browser.selected_bin.as_ref(),
                self.project_dir.as_deref(),
                &self.browser.cards,
                &self.browser.media_stats,
                self.browser.media_stats_revision,
            );
            if self.browser.media_view == ViewMode::Table && !rows.rows.is_empty() {
                body = body.push(self.media_table_header());
            }
            let model = MediaListModel {
                cards: &self.browser.cards,
                dir: self.project_dir.as_deref(),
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
        }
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
    cards: &'a super::browser::BrowserCardsService,
    dir: Option<&'a Path>,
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

impl MediaListModel<'_> {
    fn asset_stats(&self, asset: &Asset) -> (u64, i64) {
        self.rows
            .stats
            .get(&asset.id)
            .copied()
            .or_else(|| {
                let path = super::browser::list::asset_path(asset, self.dir);
                self.cards.details(&path).and_then(|details| details.stats)
            })
            .unwrap_or((0, 0))
    }

    fn asset_box(&self, row: usize, col: usize, width: f32) -> Option<Rectangle> {
        let row_data = self.rows.rows.get(row)?;
        if matches!(row_data.kind, MediaRowKind::Bin { .. }) {
            return None;
        }
        let scale = self.tokens.ui_scale;
        match self.rows.view {
            ViewMode::Grid => {
                let columns = self.rows.columns.max(1) as f32;
                let gap = 4.0 * scale;
                let cell_width = (width - gap * (columns - 1.0)) / columns;
                let x = col as f32 * (cell_width + gap);
                let thumb_width = (cell_width - 4.0 * scale).max(1.0);
                Some(Rectangle {
                    x: x + 2.0 * scale,
                    y: 2.0 * scale,
                    width: thumb_width,
                    height: thumb_width * 9.0 / 16.0,
                })
            }
            ViewMode::List => (col == 0).then_some(Rectangle {
                x: 4.0 * scale,
                y: 2.0 * scale,
                width: 56.0 * scale,
                height: 31.5 * scale,
            }),
            ViewMode::Table => {
                let height = self.row_height(row, width);
                let thumb_height = 28.0 * scale * 9.0 / 16.0;
                Some(Rectangle {
                    x: 4.0 * scale,
                    y: ((height - thumb_height) * 0.5).max(0.0),
                    width: 28.0 * scale,
                    height: thumb_height,
                })
            }
        }
    }
}

impl CardListModel for MediaListModel<'_> {
    fn inspection_theme(&self) -> Option<&ThemeTokens> {
        Some(self.tokens)
    }
    fn usage(&self, id: &AssetId) -> Option<u32> {
        Some(self.rows.usage.get(id).copied().unwrap_or(0))
    }
    fn scroll_epoch(&self) -> u64 {
        self.rows.epoch
    }

    fn model_revision(&self) -> u64 {
        let mut hash = self.rows.epoch
            ^ (self.rows.columns as u64).rotate_left(39)
            ^ self.rows.content_revision.rotate_left(17)
            ^ self.theme_fingerprint();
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

    fn row_top(&self, row: usize, width: f32) -> f32 {
        let s = self.tokens.ui_scale;
        let extra = if self.rows.view == ViewMode::Grid {
            ((width / s + 4.0) / self.rows.columns.max(1) as f32 - 8.0).max(1.0) * 9.0 / 16.0
        } else {
            0.0
        };
        self.rows
            .tops
            .get(row)
            .map_or(0.0, |top| (top + self.rows.before[row] as f32 * extra) * s)
    }
    fn row_height(&self, row: usize, width: f32) -> f32 {
        self.row_top(row + 1, width) - self.row_top(row, width)
    }
    fn total_height(&self, width: f32) -> f32 {
        self.row_top(self.row_count(), width)
    }
    fn row_at(&self, y: f32, width: f32) -> Option<usize> {
        if y < 0.0 || y >= self.total_height(width) {
            return None;
        }
        let mut low = 0;
        let mut high = self.row_count();
        while low < high {
            let mid = (low + high) / 2;
            if self.row_top(mid + 1, width) <= y {
                low = mid + 1;
            } else {
                high = mid;
            }
        }
        (low < self.row_count()).then_some(low)
    }
    fn cell_count(&self, row: usize) -> usize {
        self.rows.rows.get(row).map_or(0, |row| row.cells.len())
    }

    fn cell_at(&self, row: usize, x: f32, width: f32) -> Option<(usize, Rectangle)> {
        let height = self.row_height(row, width);
        let row = self.rows.rows.get(row)?;
        let count = row.cells.len();
        if count == 0 {
            return None;
        }
        let scale = self.tokens.ui_scale;
        let full_width =
            matches!(row.kind, MediaRowKind::Bin { .. }) || self.rows.view != ViewMode::Grid;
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
        let columns = self.rows.columns.max(1);
        let gap = 4.0 * scale;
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

    fn cell_inspectable(&self, row: usize, col: usize) -> bool {
        matches!(
            self.rows.rows.get(row).and_then(|row| row.cells.get(col)),
            Some(MediaCell::Asset(_))
        )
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
        self.asset_box(row, col, width)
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
        let height = self.row_height(row_index, width);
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
                let view = self.rows.view;
                let grid = view == ViewMode::Grid;
                for (col, cell) in row.cells.iter().enumerate() {
                    let MediaCell::Asset(id) = cell else {
                        continue;
                    };
                    let Some(rect) = self.cell_at(row_index, 0.0, width).map(|(_, rect)| rect)
                    else {
                        continue;
                    };
                    let cell_width = if grid { rect.width } else { width };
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
                        if selected && grid {
                            super::browser::list::grid_border(
                                frame,
                                Rectangle {
                                    x,
                                    y: row_top,
                                    width: cell_width,
                                    height,
                                },
                                self.tokens,
                            );
                        } else if selected {
                            frame.fill_rectangle(
                                Point::new(x, row_top),
                                iced::Size::new(2.0 * s, height),
                                self.tokens.ui.accent.to_iced(),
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
                        let box_rect = self.asset_box(row_index, col, width);
                        if let Some(box_rect) = box_rect {
                            super::browser::list::thumbnail_box(
                                frame,
                                box_rect,
                                row_top,
                                self.tokens,
                            );
                            let show_icon = if asset.kind.is_visual() {
                                let zone =
                                    hover.filter(|(c, _)| *c == col).map_or(0, |(_, zone)| zone);
                                !self
                                    .cell_ref(row_index, col)
                                    .is_some_and(|card| self.cards.has_tile(&card, zone))
                            } else {
                                true
                            };
                            if show_icon {
                                let icon_size = if view == ViewMode::Table {
                                    12.0 * s
                                } else {
                                    16.0 * s
                                };
                                let scale = icon_size / 16.0;
                                super::browser::list::asset_icon(
                                    frame,
                                    asset.kind,
                                    Point::new(
                                        box_rect.x + (box_rect.width - icon_size) * 0.5,
                                        row_top + box_rect.y + (box_rect.height - icon_size) * 0.5,
                                    ),
                                    scale,
                                    self.tokens,
                                );
                            }
                        }
                        if view == ViewMode::Grid {
                            super::browser::list::draw_text_line(
                                frame,
                                &format!(
                                    "{name} ×{count}{proxy}{vfr}{}",
                                    if missing { " (missing)" } else { "" }
                                ),
                                Point::new(x + 4.0 * s, row_top + height - 21.0 * s),
                                cell_width - 8.0 * s,
                                style::FONT_HUD * s,
                                fonts::GEIST,
                                color,
                            );
                        } else if view == ViewMode::List {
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
                            let stats = self.asset_stats(asset);
                            let ext = Path::new(&name)
                                .extension()
                                .unwrap_or_default()
                                .to_string_lossy()
                                .to_uppercase();
                            let mut parts = Vec::new();
                            if !missing && stats.0 > 0 {
                                parts.push(super::browser::list::file_size(stats.0));
                            }
                            if !ext.is_empty() {
                                parts.push(ext);
                            }
                            if asset.kind == AssetKind::Video
                                && let Some(fps) = asset.metadata.fps
                            {
                                parts.push(format!("{:.2} fps", fps.as_f64()));
                            }
                            match asset.kind {
                                AssetKind::Image => {
                                    if asset.metadata.width > 0 && asset.metadata.height > 0 {
                                        parts.push(format!(
                                            "{}×{}",
                                            asset.metadata.width, asset.metadata.height
                                        ));
                                    }
                                }
                                AssetKind::Video | AssetKind::Audio | AssetKind::ImageSequence => {
                                    parts.push(format!(
                                        "{:.2}s",
                                        asset.metadata.duration_us as f64 / 1e6
                                    ));
                                }
                                AssetKind::Lut => {}
                            }
                            super::browser::list::draw_text_line(
                                frame,
                                &parts.join(" · "),
                                Point::new(x + 66.0 * s, row_top + 18.0 * s),
                                cell_width - 70.0 * s,
                                style::FONT_HUD * s,
                                fonts::GEIST_MONO,
                                color,
                            );
                        } else {
                            let name_width = (MEDIA_TABLE_COLUMNS[0].0 * width - 38.0 * s).max(0.0);
                            super::browser::list::draw_text_line(
                                frame,
                                &format!("{name}{proxy}{vfr}"),
                                Point::new(x + 36.0 * s, row_top + 4.0 * s),
                                name_width,
                                style::FONT_HUD * s,
                                fonts::GEIST,
                                color,
                            );
                            let stats = self.asset_stats(asset);
                            let size = if missing || stats.0 == 0 {
                                "—".to_owned()
                            } else {
                                super::browser::list::file_size(stats.0)
                            };
                            let info = match asset.kind {
                                AssetKind::Image => {
                                    if asset.metadata.width > 0 && asset.metadata.height > 0 {
                                        format!(
                                            "{}×{}",
                                            asset.metadata.width, asset.metadata.height
                                        )
                                    } else {
                                        "—".to_owned()
                                    }
                                }
                                AssetKind::Lut => "—".to_owned(),
                                _ => format!("{:.2}s", asset.metadata.duration_us as f64 / 1e6),
                            };
                            let cells = [
                                size,
                                asset_kind_label(asset.kind).to_owned(),
                                info,
                                format!("×{count}"),
                            ];
                            let mut offset = MEDIA_TABLE_COLUMNS[0].0;
                            for (index, label) in cells.into_iter().enumerate() {
                                let span = MEDIA_TABLE_COLUMNS[index + 1].0;
                                super::browser::list::draw_text_line(
                                    frame,
                                    &label,
                                    Point::new(offset * width + 4.0 * s, row_top + 5.0 * s),
                                    (span * width - 8.0 * s).max(0.0),
                                    10.0 * s,
                                    fonts::GEIST_MONO,
                                    self.tokens.ui.text_secondary.to_iced(),
                                );
                                offset += span;
                            }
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

    fn add_asset(
        app: &mut App,
        id: &str,
        kind: AssetKind,
        path: &Path,
        metadata: AssetMetadata,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let seeded_metadata = metadata.clone();
        let mut asset = Asset::new(
            id.into(),
            kind,
            "",
            path.to_string_lossy().into_owned(),
            metadata,
        );
        asset.status = kerframe_core::AssetStatus::Online;
        app.apply_transaction(Transaction::new(
            "Add asset",
            EditSource::Human,
            vec![EditCommand::AddAsset { asset }],
        ))?;
        let stats = std::fs::metadata(path).map(|m| (m.len(), 1)).ok();
        app.browser
            .cards
            .seed_test_details(path.to_path_buf(), seeded_metadata, stats);
        Ok(())
    }

    #[test]
    fn table_mode_sorts_assets_by_size_and_keeps_columns_hit_testable()
    -> Result<(), Box<dyn std::error::Error>> {
        use iced::advanced::layout;
        use iced::advanced::widget::Tree;
        let temp = tempfile::tempdir()?;
        let small = temp.path().join("small.mp4");
        let medium = temp.path().join("medium.wav");
        let large = temp.path().join("large.mp4");
        std::fs::write(&small, vec![0u8; 10])?;
        std::fs::write(&medium, vec![0u8; 20])?;
        std::fs::write(&large, vec![0u8; 30])?;
        let mut app =
            test_app_with_project(Project::new(kerframe_core::CanvasSettings::default()))?;
        add_asset(
            &mut app,
            "small",
            AssetKind::Video,
            &small,
            AssetMetadata {
                duration_us: 1_000_000,
                width: 640,
                height: 360,
                ..Default::default()
            },
        )?;
        add_asset(
            &mut app,
            "medium",
            AssetKind::Audio,
            &medium,
            AssetMetadata {
                duration_us: 3_000_000,
                audio_streams: vec![kerframe_core::AudioStreamInfo {
                    stream_index: 0,
                    codec: "pcm".into(),
                    sample_rate: 48_000,
                    channels: 2,
                    language: None,
                }],
                ..Default::default()
            },
        )?;
        add_asset(
            &mut app,
            "large",
            AssetKind::Video,
            &large,
            AssetMetadata {
                duration_us: 2_000_000,
                width: 1280,
                height: 720,
                ..Default::default()
            },
        )?;
        let rows = app.browser.media_cache.borrow_mut().rows(
            &app.snapshot,
            "",
            ViewMode::Table,
            2,
            1,
            false,
            None,
            Some(temp.path()),
            &app.browser.cards,
            &app.browser.media_stats,
            app.browser.media_stats_revision,
        );
        let order: Vec<String> = rows
            .rows
            .iter()
            .filter_map(|row| row.cells.first())
            .filter_map(|cell| match cell {
                MediaCell::Asset(id) => Some(id.as_str().to_owned()),
                MediaCell::Bin(_) => None,
            })
            .collect();
        assert_eq!(order, ["small", "medium", "large"]);
        assert_eq!(rows.rows[0].height_logical, 24.0);
        let model = MediaListModel {
            cards: &app.browser.cards,
            dir: Some(temp.path()),
            rows: std::sync::Arc::clone(&rows),
            project: std::sync::Arc::clone(&app.snapshot),
            tokens: &app.tokens,
            selected_asset: None,
            proxy_assets: &app.proxy_assets,
            selected_bin: None,
            renaming_bin: None,
        };
        for (row, asset_id) in ["small", "medium", "large"].iter().enumerate() {
            assert!(model.cell_inspectable(row, 0));
            let (col, rect) = model.cell_at(row, 200.0, 320.0).ok_or("table hit")?;
            assert_eq!(col, 0);
            assert_eq!(rect.width, 320.0);
            let (_, top) = (0, model.row_top(row, 320.0));
            let next = model.row_top(row + 1, 320.0);
            assert!((next - top - 24.0 * app.tokens.ui_scale).abs() < 0.01);
            if *asset_id != "medium" {
                let thumb = model.thumb_rect(row, 0, 320.0).ok_or("thumb")?;
                assert!((thumb.width * 9.0 / 16.0 - thumb.height).abs() < 0.01);
            } else {
                assert!(model.thumb_rect(row, 0, 320.0).is_none());
            }
        }
        let mut renderer = crate::app::tests::test_renderer()?;
        let widget = CardListWidget::new(
            model,
            std::sync::Arc::clone(&app.browser.cards),
            std::sync::Arc::clone(&app.snapshot),
            Some(temp.path().to_path_buf()),
            std::sync::Arc::clone(&app.browser.drag),
        );
        let mut element: Element<'_, Message> = widget.into();
        let mut tree = Tree::new(&element);
        let node = element.as_widget_mut().layout(
            &mut tree,
            &renderer,
            &layout::Limits::new(iced::Size::ZERO, iced::Size::new(320.0, 240.0)),
        );
        let theme = crate::theme::iced_theme(&app.tokens);
        let style = iced::advanced::renderer::Style::default();
        element.as_widget().draw(
            &tree,
            &mut renderer,
            &theme,
            &style,
            layout::Layout::new(&node),
            iced::mouse::Cursor::Unavailable,
            &node.bounds(),
        );
        Ok(())
    }

    #[test]
    fn media_bins_are_not_inspectable() -> Result<(), Box<dyn std::error::Error>> {
        use super::super::browser::list::CardListModel;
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
        let rows = app.browser.media_cache.borrow_mut().rows(
            &app.snapshot,
            "",
            ViewMode::Table,
            2,
            0,
            false,
            None,
            None,
            &app.browser.cards,
            &app.browser.media_stats,
            app.browser.media_stats_revision,
        );
        let model = MediaListModel {
            cards: &app.browser.cards,
            dir: None,
            rows,
            project: std::sync::Arc::clone(&app.snapshot),
            tokens: &app.tokens,
            selected_asset: None,
            proxy_assets: &app.proxy_assets,
            selected_bin: None,
            renaming_bin: None,
        };
        let bin = (0..model.row_count())
            .find(|&row| matches!(model.rows.rows[row].kind, MediaRowKind::Bin { .. }))
            .ok_or("missing bin")?;
        assert!(!model.cell_inspectable(bin, 0));
        Ok(())
    }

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
        let rows = app.browser.media_cache.borrow_mut().rows(
            &app.snapshot,
            "",
            ViewMode::Grid,
            2,
            0,
            false,
            None,
            None,
            &app.browser.cards,
            &app.browser.media_stats,
            app.browser.media_stats_revision,
        );
        let model = MediaListModel {
            cards: &app.browser.cards,
            dir: None,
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
