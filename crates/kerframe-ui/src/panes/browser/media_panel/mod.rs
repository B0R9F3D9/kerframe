//! Media Pool bins UI, virtualized asset list, cached usage counts and batch Relink.

use kerframe_design::icons::Icon;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use iced::{Point, Rectangle};
use kerframe_core::{Asset, AssetId, AssetKind, AssetMetadata, MediaBinId, Project};
use kerframe_session::media::probe_file;

use super::list::{CardListModel, DragPayload};
use super::{CardRef, ViewMode};
use crate::protocol::{MediaMenuTarget, Message, RelinkTarget};

use kerframe_design::fonts;
use kerframe_design::style;
use kerframe_design::theme::ThemeTokens;

pub(crate) use super::media_model::{
    MediaCell, MediaRowKind, MediaRows, asset_display_name, asset_kind_label,
};

pub(crate) const MEDIA_TABLE_COLUMNS: [(f32, &str); 5] = [
    (0.32, "Name"),
    (0.17, "Size"),
    (0.17, "Type"),
    (0.18, "Duration"),
    (0.16, "Used"),
];

pub(crate) struct MediaListModel<'a> {
    pub(crate) cards: std::sync::Arc<super::BrowserCardsService>,
    pub(crate) dir: Option<&'a Path>,
    pub(crate) rows: std::sync::Arc<MediaRows>,
    pub(crate) project: std::sync::Arc<kerframe_core::ProjectSnapshot>,
    pub(crate) tokens: &'a ThemeTokens,
    pub(crate) selected_asset: Option<&'a AssetId>,
    pub(crate) proxy_assets: &'a BTreeSet<AssetId>,
    pub(crate) selected_bin: Option<MediaBinId>,
    pub(crate) renaming_bin: Option<&'a MediaBinId>,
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

#[derive(Clone, Copy)]
struct MediaCellBox {
    row: usize,
    col: usize,
    x: f32,
    y: f32,
    width: f32,
    row_width: f32,
    height: f32,
    grid: bool,
    selected: bool,
    hovered: bool,
    hover_zone: u8,
}

impl MediaListModel<'_> {
    fn draw_bin_row(
        &self,
        frame: &mut iced::widget::canvas::Frame,
        row: &super::media_model::MediaRow,
        row_index: usize,
        row_top: f32,
        width: f32,
        id: &MediaBinId,
        name: &str,
    ) {
        let s = self.tokens.ui_scale;
        let height = self.row_height(row_index, width);
        let selected = self.selected_bin.as_ref() == Some(id);
        if selected {
            frame.fill_rectangle(
                Point::new(0.0, row_top),
                iced::Size::new(width, height),
                self.tokens.ui.bg_hover.to_iced(),
            );
        }
        if self.renaming_bin == Some(id) {
            return;
        }
        let indent = row.depth as f32 * 10.0 * s;
        if !row.cells.is_empty() {
            Icon::ChevronRight.draw(
                frame,
                Point::new(4. * s + indent, row_top + 5. * s),
                12. * s,
                self.tokens.ui.text_secondary.to_iced(),
            );
        }
        super::list::draw_text_line(
            frame,
            name,
            Point::new(18. * s + indent, row_top + 5. * s),
            width - indent - 24. * s,
            style::FONT_HUD * s,
            fonts::GEIST,
            if selected {
                self.tokens.ui.accent.to_iced()
            } else {
                self.tokens.ui.text_primary.to_iced()
            },
        );
    }

    fn draw_media_cell(
        &self,
        frame: &mut iced::widget::canvas::Frame,
        cell: MediaCellBox,
        asset: &Asset,
    ) {
        self.draw_media_selection(frame, cell);
        self.draw_media_thumbnail(frame, cell, asset);
        match self.rows.view {
            ViewMode::Grid => self.draw_media_grid_caption(frame, cell, asset),
            ViewMode::List => self.draw_media_list_caption(frame, cell, asset),
            ViewMode::Table => self.draw_media_table_caption(frame, cell, asset),
        }
    }

    fn draw_media_selection(&self, frame: &mut iced::widget::canvas::Frame, cell: MediaCellBox) {
        let s = self.tokens.ui_scale;
        if cell.selected || cell.hovered {
            frame.fill_rectangle(
                Point::new(cell.x, cell.y),
                iced::Size::new(cell.width, cell.height),
                if cell.selected {
                    self.tokens.ui.bg_hover
                } else {
                    self.tokens.ui.bg_surface
                }
                .to_iced(),
            );
        }
        if cell.selected && cell.grid {
            super::list::grid_border(
                frame,
                Rectangle {
                    x: cell.x,
                    y: cell.y,
                    width: cell.width,
                    height: cell.height,
                },
                self.tokens,
            );
        } else if cell.selected {
            frame.fill_rectangle(
                Point::new(cell.x, cell.y),
                iced::Size::new(2.0 * s, cell.height),
                self.tokens.ui.accent.to_iced(),
            );
        }
    }

    fn draw_media_thumbnail(
        &self,
        frame: &mut iced::widget::canvas::Frame,
        cell: MediaCellBox,
        asset: &Asset,
    ) {
        let s = self.tokens.ui_scale;
        let Some(box_rect) = self.asset_box(cell.row, cell.col, cell.row_width) else {
            return;
        };
        super::list::thumbnail_box(frame, box_rect, cell.y, self.tokens);
        let show_icon = if asset.kind.is_visual() {
            !self
                .cell_ref(cell.row, cell.col)
                .is_some_and(|card| self.cards.has_tile(&card, cell.hover_zone))
        } else {
            true
        };
        if !show_icon {
            return;
        }
        let icon_size = if self.rows.view == ViewMode::Table {
            12.0 * s
        } else {
            16.0 * s
        };
        let scale = icon_size / 16.0;
        super::list::asset_icon(
            frame,
            asset.kind,
            Point::new(
                box_rect.x + (box_rect.width - icon_size) * 0.5,
                cell.y + box_rect.y + (box_rect.height - icon_size) * 0.5,
            ),
            scale,
            self.tokens,
        );
    }

    fn media_caption_parts(
        &self,
        asset: &Asset,
    ) -> (String, u32, &'static str, &'static str, bool) {
        let name = asset_display_name(asset);
        let count = self.rows.usage.get(&asset.id).copied().unwrap_or(0);
        let proxy = if self.proxy_assets.contains(&asset.id) {
            " Proxy"
        } else {
            ""
        };
        let vfr = if asset.metadata.is_vfr { " VFR" } else { "" };
        let missing = asset.status == kerframe_core::AssetStatus::MissingMedia;
        (name, count, proxy, vfr, missing)
    }

    fn media_caption_color(&self, cell: MediaCellBox, missing: bool) -> iced::Color {
        if missing {
            self.tokens.ui.danger.to_iced()
        } else if cell.selected {
            self.tokens.ui.accent.to_iced()
        } else {
            self.tokens.ui.text_secondary.to_iced()
        }
    }

    fn media_caption_text(&self, asset: &Asset) -> String {
        let (name, count, proxy, vfr, missing) = self.media_caption_parts(asset);
        format!(
            "{name} ×{count}{proxy}{vfr}{}",
            if missing { " (missing)" } else { "" }
        )
    }

    fn draw_media_grid_caption(
        &self,
        frame: &mut iced::widget::canvas::Frame,
        cell: MediaCellBox,
        asset: &Asset,
    ) {
        let s = self.tokens.ui_scale;
        let label = self.media_caption_text(asset);
        let missing = asset.status == kerframe_core::AssetStatus::MissingMedia;
        super::list::draw_text_line(
            frame,
            &label,
            Point::new(cell.x + 4.0 * s, cell.y + cell.height - 21.0 * s),
            cell.width - 8.0 * s,
            style::FONT_HUD * s,
            fonts::GEIST,
            self.media_caption_color(cell, missing),
        );
    }

    fn draw_media_list_caption(
        &self,
        frame: &mut iced::widget::canvas::Frame,
        cell: MediaCellBox,
        asset: &Asset,
    ) {
        let s = self.tokens.ui_scale;
        let missing = asset.status == kerframe_core::AssetStatus::MissingMedia;
        let color = self.media_caption_color(cell, missing);
        let label = self.media_caption_text(asset);
        super::list::draw_text_line(
            frame,
            &label,
            Point::new(cell.x + 66.0 * s, cell.y + 4.0 * s),
            cell.width - 70.0 * s,
            style::FONT_HUD * s,
            fonts::GEIST,
            color,
        );
        let stats = self.asset_stats(asset);
        let name = asset_display_name(asset);
        let ext = Path::new(&name)
            .extension()
            .unwrap_or_default()
            .to_string_lossy()
            .to_uppercase();
        let mut parts = Vec::new();
        if !missing && stats.0 > 0 {
            parts.push(super::list::file_size(stats.0));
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
                parts.push(format!("{:.2}s", asset.metadata.duration_us as f64 / 1e6));
            }
            AssetKind::Lut => {}
        }
        super::list::draw_text_line(
            frame,
            &parts.join(" | "),
            Point::new(cell.x + 66.0 * s, cell.y + 18.0 * s),
            cell.width - 70.0 * s,
            style::FONT_HUD * s,
            fonts::GEIST_MONO,
            color,
        );
    }

    fn draw_media_table_caption(
        &self,
        frame: &mut iced::widget::canvas::Frame,
        cell: MediaCellBox,
        asset: &Asset,
    ) {
        let s = self.tokens.ui_scale;
        let (name, count, proxy, vfr, missing) = self.media_caption_parts(asset);
        let color = self.media_caption_color(cell, missing);
        let name_width = (MEDIA_TABLE_COLUMNS[0].0 * cell.row_width - 38.0 * s).max(0.0);
        super::list::draw_text_line(
            frame,
            &format!("{name}{proxy}{vfr}"),
            Point::new(cell.x + 36.0 * s, cell.y + 4.0 * s),
            name_width,
            style::FONT_HUD * s,
            fonts::GEIST,
            color,
        );
        let stats = self.asset_stats(asset);
        let size = if missing || stats.0 == 0 {
            "—".to_owned()
        } else {
            super::list::file_size(stats.0)
        };
        let info = match asset.kind {
            AssetKind::Image => {
                if asset.metadata.width > 0 && asset.metadata.height > 0 {
                    format!("{}×{}", asset.metadata.width, asset.metadata.height)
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
            super::list::draw_text_line(
                frame,
                &label,
                Point::new(offset * cell.row_width + 4.0 * s, cell.y + 5.0 * s),
                (span * cell.row_width - 8.0 * s).max(0.0),
                10.0 * s,
                fonts::GEIST_MONO,
                self.tokens.ui.text_secondary.to_iced(),
            );
            offset += span;
        }
    }
}

impl MediaListModel<'_> {
    fn asset_stats(&self, asset: &Asset) -> (u64, i64) {
        self.rows
            .stats
            .get(&asset.id)
            .copied()
            .or_else(|| {
                let path = super::list::asset_path(asset, self.dir);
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
        if let Some(bin) = self.selected_bin.as_ref() {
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
                self.draw_bin_row(frame, row, row_index, row_top, width, id, name);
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
                        let cell = MediaCellBox {
                            row: row_index,
                            col,
                            x,
                            y: row_top,
                            width: cell_width,
                            row_width: width,
                            height,
                            grid,
                            selected: self.selected_asset == Some(id),
                            hovered: hover.is_some_and(|(hover_col, _)| hover_col == col),
                            hover_zone: hover
                                .filter(|(c, _)| *c == col)
                                .map_or(0, |(_, zone)| zone),
                        };
                        self.draw_media_cell(frame, cell, asset);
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

/// Builds a relocation plan for missing assets using the chosen file and its directory.
pub(crate) fn plan_relink(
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
