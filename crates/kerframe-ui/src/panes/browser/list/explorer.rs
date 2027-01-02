use std::sync::Arc;

use iced::widget::canvas;
use iced::{Point, Rectangle, Size};

use super::super::cards::{self, BrowserCardsService, CardRef};
use super::super::item_draw::{
    clock, date, draw_text_line, file_size, grid_border, icon, thumbnail_box,
};
use super::{CardListModel, DragPayload};
use crate::panes::browser::EntryKind;
use crate::panes::browser::Event;
use crate::panes::browser::directory::DirSnapshot;
use crate::protocol::Message;
use crate::protocol::ViewMode;
use kerframe_design::fonts;
use kerframe_design::style;
use kerframe_design::theme::ThemeTokens;
use kerframe_design::widgets::elided;

pub(crate) struct ExplorerListModel<'a> {
    pub cards: Arc<BrowserCardsService>,
    pub snapshot: Arc<DirSnapshot>,
    pub indices: Arc<[u32]>,
    pub selected_index: Option<u32>,
    pub expanded: bool,
    pub epoch: u64,
    pub content_revision: u64,
    pub tokens: &'a ThemeTokens,
    pub view: ViewMode,
    pub columns: usize,
    pub row_height: f32,
}

#[derive(Clone, Copy)]
struct CellBox {
    row: usize,
    col: usize,
    index: usize,
    x: f32,
    y: f32,
    width: f32,
    row_width: f32,
    grid: bool,
    selected: bool,
    hovered: bool,
    hover_zone: u8,
}

impl ExplorerListModel<'_> {
    fn entry_at(&self, row: usize, col: usize) -> Option<usize> {
        self.indices
            .get(row * self.columns + col)
            .map(|&index| index as usize)
    }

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

    fn draw_cell_selection(&self, frame: &mut canvas::Frame, cell: CellBox) {
        let s = self.tokens.ui_scale;
        let ui = &self.tokens.ui;
        if cell.selected || cell.hovered {
            frame.fill_rectangle(
                Point::new(cell.x, cell.y),
                Size::new(cell.width, self.row_height(0, cell.row_width)),
                if cell.selected {
                    ui.bg_hover
                } else {
                    ui.bg_surface
                }
                .to_iced(),
            );
        }
        if cell.selected && cell.grid {
            grid_border(
                frame,
                Rectangle {
                    x: cell.x,
                    y: cell.y,
                    width: cell.width,
                    height: self.row_height(cell.row, cell.row_width),
                },
                self.tokens,
            );
        } else if cell.selected {
            frame.fill_rectangle(
                Point::new(cell.x, cell.y),
                Size::new(2. * s, self.row_height(cell.row, cell.row_width)),
                ui.accent.to_iced(),
            );
        }
    }

    fn draw_cell_thumbnail(&self, frame: &mut canvas::Frame, cell: CellBox, kind: EntryKind) {
        let s = self.tokens.ui_scale;
        if let Some(rect) = self.thumb_rect(cell.row, cell.col, cell.row_width) {
            thumbnail_box(frame, rect, cell.y, self.tokens);
        }
        if kind.is_visual()
            && self
                .cell_ref(cell.row, cell.col)
                .is_some_and(|card| self.cards.has_tile(&card, cell.hover_zone))
        {
            return;
        }
        let x = if cell.grid {
            cell.width / 2. - 8. * s
        } else if self.view == ViewMode::Table {
            10. * s
        } else {
            16. * s
        };
        let y = cell.y
            + if cell.grid {
                self.row_height(0, cell.row_width) / 2. - 18. * s
            } else {
                8. * s
            };
        icon(frame, kind, Point::new(cell.x + x, y), s, self.tokens);
    }

    fn draw_cell_labels(
        &self,
        frame: &mut canvas::Frame,
        cell: CellBox,
        kind: EntryKind,
        details: &cards::Details,
    ) {
        let s = self.tokens.ui_scale;
        let ui = &self.tokens.ui;
        let name = self.snapshot.name(cell.index);
        let label = if !self.expanded && self.snapshot.frames(cell.index) > 1 {
            format!("{name} ×{}", self.snapshot.frames(cell.index))
        } else {
            name.to_owned()
        };
        let inset = if cell.grid {
            4.
        } else if self.view == ViewMode::Table {
            35.
        } else {
            48.
        } * s;
        let y = cell.y
            + if cell.grid {
                self.row_height(0, cell.row_width) - 20. * s
            } else {
                8. * s
            };
        let reserved = if cell.grid || self.view == ViewMode::Table {
            0.
        } else {
            self.draw_cell_meta(frame, cell, kind, name, details)
        };
        draw_text_line(
            frame,
            &label,
            Point::new(cell.x + inset, y),
            cell.width
                * if self.view == ViewMode::Table {
                    0.35
                } else {
                    1.
                }
                - inset
                - 3. * s
                - reserved,
            style::FONT_HUD * s,
            fonts::GEIST,
            if cell.selected {
                ui.accent
            } else {
                ui.text_primary
            }
            .to_iced(),
        );
    }

    fn draw_cell_meta(
        &self,
        frame: &mut canvas::Frame,
        cell: CellBox,
        kind: EntryKind,
        name: &str,
        details: &cards::Details,
    ) -> f32 {
        let s = self.tokens.ui_scale;
        let ui = &self.tokens.ui;
        let y = cell.y + 8. * s;
        let info = match details.metadata.as_deref() {
            Some(m) if kind == EntryKind::Images => format!(
                "{}×{} | {}",
                m.width,
                m.height,
                name.rsplit('.').next().unwrap_or_default().to_uppercase()
            ),
            Some(m) if kind == EntryKind::Audio => format!(
                "{} | {}k",
                clock(m.duration_us),
                m.audio_streams.first().map_or(0, |v| v.sample_rate / 1000)
            ),
            Some(m) => format!(
                "{} | {}p{:.0}",
                clock(m.duration_us),
                m.height,
                m.fps.map_or(0., |v| v.as_f64())
            ),
            None => details
                .stats
                .map(|(size, _)| file_size(size))
                .unwrap_or_default(),
        };
        if info.is_empty() {
            return 0.;
        }
        let vfr = details.metadata.as_deref().is_some_and(|m| m.is_vfr);
        let reserved = (elided::measure_text(&info, 11. * s, fonts::GEIST_MONO)
            + if vfr { 36. * s } else { 9. * s })
        .min(cell.width * 0.57);
        if vfr {
            draw_text_line(
                frame,
                "VFR",
                Point::new(cell.x + cell.width - 32. * s, y),
                26. * s,
                11. * s,
                fonts::GEIST_MONO,
                ui.warning.to_iced(),
            );
        }
        draw_text_line(
            frame,
            &info,
            Point::new(cell.x + cell.width - reserved, y),
            reserved - if vfr { 34. * s } else { 7. * s },
            11. * s,
            fonts::GEIST_MONO,
            ui.text_muted.to_iced(),
        );
        reserved
    }

    fn draw_cell_table(
        &self,
        frame: &mut canvas::Frame,
        cell: CellBox,
        kind: EntryKind,
        details: &cards::Details,
    ) {
        let s = self.tokens.ui_scale;
        let ui = &self.tokens.ui;
        let y = cell.y + 8. * s;
        let (bytes, mtime) = details
            .stats
            .unwrap_or_else(|| self.snapshot.stats(cell.index));
        for (offset, span, label) in [
            (
                0.35,
                0.19,
                if kind == EntryKind::Folder {
                    String::new()
                } else if details.stats.is_none() && mtime == 0 {
                    "—".to_owned()
                } else {
                    file_size(bytes)
                },
            ),
            (0.54, 0.17, kind.label().into()),
            (0.71, 0.29, date(mtime)),
        ] {
            draw_text_line(
                frame,
                &label,
                Point::new(cell.x + offset * cell.width, y),
                span * cell.width,
                10. * s,
                fonts::GEIST,
                ui.text_secondary.to_iced(),
            );
        }
    }
}

impl CardListModel for ExplorerListModel<'_> {
    fn inspection_theme(&self) -> Option<&ThemeTokens> {
        Some(self.tokens)
    }
    fn scroll_epoch(&self) -> u64 {
        self.epoch
    }

    fn model_revision(&self) -> u64 {
        let selected = u64::from(self.selected_index.unwrap_or(u32::MAX));
        (self.content_revision
            ^ (self.columns as u64).rotate_left(45)
            ^ u64::from(self.view as u8).rotate_left(53))
        .rotate_left(13)
        .wrapping_mul(0x9E37_79B9_7F4A_7C15)
            ^ selected.rotate_left(29)
            ^ u64::from(self.expanded).rotate_left(41)
            ^ self.theme_fingerprint()
            ^ (self.row_height.to_bits() as u64)
    }

    fn row_count(&self) -> usize {
        self.indices.len().div_ceil(self.columns)
    }

    fn row_top(&self, row: usize, width: f32) -> f32 {
        row as f32 * self.row_height(0, width)
    }

    fn row_height(&self, _row: usize, width: f32) -> f32 {
        if self.columns > 1 {
            (width / self.columns as f32 - 8. * self.tokens.ui_scale).max(1.) * 9. / 16.
                + 28. * self.tokens.ui_scale
        } else {
            self.row_height
        }
    }

    fn total_height(&self, width: f32) -> f32 {
        self.row_count() as f32 * self.row_height(0, width)
    }

    fn row_at(&self, y: f32, width: f32) -> Option<usize> {
        if y < 0.0 || self.indices.is_empty() {
            return None;
        }
        let row = (y / self.row_height(0, width).max(1.0)).floor() as usize;
        (row < self.row_count()).then_some(row)
    }

    fn cell_count(&self, row: usize) -> usize {
        self.indices
            .len()
            .saturating_sub(row * self.columns)
            .min(self.columns)
    }
    fn cell_at(&self, row: usize, x: f32, width: f32) -> Option<(usize, Rectangle)> {
        let w = width / self.columns as f32;
        let col = (x / w) as usize;
        (col < self.cell_count(row)).then_some((
            col,
            Rectangle {
                x: col as f32 * w,
                y: 0.,
                width: w,
                height: self.row_height(0, width),
            },
        ))
    }
    fn cell_visual(&self, row: usize, col: usize) -> bool {
        let Some(index) = self.entry_at(row, col) else {
            return false;
        };
        !self.snapshot.is_folder(index) && self.snapshot.kind(index).is_visual()
    }

    fn cell_inspectable(&self, row: usize, col: usize) -> bool {
        let Some(index) = self.entry_at(row, col) else {
            return false;
        };
        !self.snapshot.is_folder(index)
    }

    fn cell_ref(&self, row: usize, col: usize) -> Option<CardRef> {
        let index = self.entry_at(row, col)?;
        if self.snapshot.is_folder(index) {
            return None;
        }
        let kind = self.snapshot.kind(index);
        Some(CardRef::File {
            path: self.snapshot.path(index),
            visual: kind.is_visual(),
        })
    }

    fn thumb_rect(&self, row: usize, col: usize, width: f32) -> Option<Rectangle> {
        if !self.cell_visual(row, col) {
            return None;
        }
        let s = self.tokens.ui_scale;
        let w = width / self.columns as f32;
        let tw = if self.columns > 1 {
            (w - 8. * s).max(1.)
        } else {
            (if self.view == ViewMode::Table {
                28.
            } else {
                40.
            }) * s
        };
        Some(Rectangle {
            x: w * col as f32 + 4. * s,
            y: if self.columns > 1 {
                4. * s
            } else {
                (self.row_height(0, width) - tw * 9. / 16.) / 2.
            },
            width: tw,
            height: tw * 9. / 16.,
        })
    }
    fn draw_row(
        &self,
        frame: &mut canvas::Frame,
        row: usize,
        row_top: f32,
        width: f32,
        hover: Option<(usize, u8)>,
    ) {
        let w = width / self.columns as f32;
        for col in 0..self.cell_count(row) {
            let raw = self.indices[row * self.columns + col];
            let index = raw as usize;
            let kind = self.snapshot.kind(index);
            let cell = CellBox {
                row,
                col,
                index,
                x: w * col as f32,
                y: row_top,
                width: w,
                row_width: width,
                grid: self.columns > 1,
                selected: self.selected_index == Some(raw),
                hovered: hover.is_some_and(|(c, _)| c == col),
                hover_zone: hover.filter(|(c, _)| *c == col).map_or(0, |(_, zone)| zone),
            };
            self.draw_cell_selection(frame, cell);
            self.draw_cell_thumbnail(frame, cell, kind);
            let details =
                if !cell.grid && (kind != EntryKind::Folder || self.view == ViewMode::Table) {
                    self.cards
                        .details(&self.snapshot.path(index))
                        .unwrap_or_default()
                } else {
                    Default::default()
                };
            self.draw_cell_labels(frame, cell, kind, &details);
            if self.view == ViewMode::Table {
                self.draw_cell_table(frame, cell, kind, &details);
            }
        }
    }

    fn activate(&self, row: usize, col: usize, double: bool, _point: Point) -> Option<Message> {
        let index = self.entry_at(row, col)?;
        let path = self.snapshot.path(index);
        if self.snapshot.is_folder(index) {
            return Some(Message::Browser(Event::Browse(path)));
        }
        if double
            || matches!(
                self.snapshot.kind(index),
                EntryKind::Video | EntryKind::Audio | EntryKind::Images
            )
        {
            Some(Message::Browser(Event::Open(path)))
        } else {
            Some(Message::Browser(Event::Select(path)))
        }
    }

    fn right_click(&self, _row: usize, _col: usize, _point: Point) -> Option<Message> {
        None
    }

    fn empty_right_click(&self, _point: Point) -> Option<Message> {
        None
    }

    fn drag(&self, row: usize, col: usize) -> Option<DragPayload> {
        let index = self.entry_at(row, col)?;
        if self.snapshot.is_folder(index) {
            return None;
        }
        Some(DragPayload::Path(self.snapshot.path(index)))
    }

    fn scroll_background(&self) -> iced::Color {
        self.tokens.ui.bg_panel.to_iced()
    }

    fn scroll_bar_color(&self) -> iced::Color {
        self.tokens.ui.border_strong.to_iced()
    }
}
