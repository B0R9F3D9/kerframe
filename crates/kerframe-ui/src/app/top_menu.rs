//! Top menu bar geometry, hover state machine and the cascading `Open Recent` submenu.

use std::path::Path;

use crate::app::App;
use crate::app::Message;
use iced::Task;
use iced::{Point, Rectangle, Size};
use kerframe_design::fonts;
use kerframe_design::style;
use kerframe_design::widgets::elided;
use kerframe_design::widgets::menu;
use std::time::Duration;

pub(super) const TOP_MENU_BAR_HEIGHT: f32 = 36.0;
pub(super) const TOP_MENU_PAD: f32 = 4.0;
pub(super) const TOP_MENU_RULE_HEIGHT: f32 = 9.0;
pub(super) const TOP_MENU_ITEM_HEIGHT: f32 = style::CONTROL_HEIGHT;
pub(super) const OPEN_RECENT_INDEX: usize = 2;
pub(super) const FILE_MENU_ITEM_COUNT: usize = 10;
pub(super) const FILE_MENU_RULE_COUNT: usize = 3;
pub(super) const SUBMENU_MAX_WIDTH: f32 = 320.0;
pub(super) const SUBMENU_MIN_WIDTH: f32 = 152.0;
pub(super) const SUBMENU_MAX_HEIGHT: f32 = 260.0;
pub(super) const SUBMENU_HORIZONTAL_PADDING: f32 = 24.0;
const SUBMENU_VERTICAL_PADDING: f32 = 8.0;
const SAFE_TRIANGLE_VERTICAL_MARGIN: f32 = 6.0;
const MENU_SCREEN_MARGIN: f32 = 6.0;
pub(super) const SUBMENU_GRACE: Duration = Duration::from_millis(190);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TopMenu {
    File,
    Edit,
    View,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SubmenuId {
    OpenRecent,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum MenuItemId {
    NewProject,
    OpenProject,
    OpenRecent,
    Save,
    SaveAs,
    ProjectSettings,
    Export,
    ExportStill,
    OpenLogs,
    ExportDiagnostics,
}

impl TopMenu {
    #[must_use]
    pub(super) const fn label(self) -> &'static str {
        match self {
            Self::File => "File",
            Self::Edit => "Edit",
            Self::View => "View",
        }
    }

    #[must_use]
    pub(super) const fn popup_x(self) -> f32 {
        match self {
            Self::File => 6.0,
            Self::Edit => 46.0,
            Self::View => 86.0,
        }
    }
}

const FILE_MENU_ITEMS: [(MenuItemId, &str, Option<&str>); FILE_MENU_ITEM_COUNT] = [
    (MenuItemId::NewProject, "New Project", None),
    (MenuItemId::OpenProject, "Open…", None),
    (MenuItemId::OpenRecent, "Open Recent", Some("›")),
    (MenuItemId::Save, "Save", None),
    (MenuItemId::SaveAs, "Save As…", None),
    (MenuItemId::ProjectSettings, "Project Settings…", None),
    (MenuItemId::Export, "Export…", None),
    (MenuItemId::ExportStill, "Export Still Frame…", None),
    (MenuItemId::OpenLogs, "Open Logs Folder", None),
    (
        MenuItemId::ExportDiagnostics,
        "Export Diagnostic Bundle…",
        None,
    ),
];

/// Vertical rules follow the first three groups of the File menu.
const FILE_MENU_GROUP_BREAKS: [usize; FILE_MENU_RULE_COUNT] = [2, 4, 5];

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct SafeTriangle {
    pub points: [Point; 3],
    pub anchor: Point,
}

impl SafeTriangle {
    fn new(anchor: Point, top: Point, bottom: Point) -> Self {
        Self {
            points: [anchor, top, bottom],
            anchor,
        }
    }

    #[must_use]
    fn with_anchor(self, anchor: Point) -> Self {
        let mut points = self.points;
        points[0] = anchor;
        Self { points, anchor }
    }

    #[must_use]
    pub(super) fn contains(&self, point: Point) -> bool {
        point_in_safe_triangle(point, &self.points)
    }

    #[must_use]
    pub(super) fn advance_toward_submenu(self, point: Point, near_x: f32) -> Self {
        let current = (near_x - self.anchor.x).abs();
        let next = (near_x - point.x).abs();
        if next < current {
            self.with_anchor(point)
        } else {
            self
        }
    }
}

/// Inclusive barycentric/cross-product test; points on any edge count as inside.
#[must_use]
pub(super) fn point_in_safe_triangle(point: Point, points: &[Point; 3]) -> bool {
    fn cross(a: Point, b: Point, p: Point) -> f64 {
        (f64::from(b.x) - f64::from(a.x)) * (f64::from(p.y) - f64::from(a.y))
            - (f64::from(b.y) - f64::from(a.y)) * (f64::from(p.x) - f64::from(a.x))
    }
    let edges = [
        cross(points[0], points[1], point),
        cross(points[1], points[2], point),
        cross(points[2], points[0], point),
    ];
    let has_negative = edges.iter().any(|value| *value < 0.0);
    let has_positive = edges.iter().any(|value| *value > 0.0);
    !(has_negative && has_positive)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct OpenRecentMetrics {
    pub width: f32,
    pub scroll_height: f32,
    pub height: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct TopMenuLayout {
    pub file_menu: Rectangle,
    pub items: [(MenuItemId, Rectangle); FILE_MENU_ITEM_COUNT],
    pub open_recent_row: Rectangle,
    pub submenu: Rectangle,
    pub flipped: bool,
    pub triangle: [Point; 2],
}

impl TopMenuLayout {
    #[must_use]
    pub(super) fn near_x(&self) -> f32 {
        if self.flipped {
            self.submenu.x + self.submenu.width
        } else {
            self.submenu.x
        }
    }

    #[must_use]
    pub(super) fn triangle(&self, anchor: Point) -> SafeTriangle {
        SafeTriangle::new(anchor, self.triangle[0], self.triangle[1])
    }

    #[must_use]
    pub(super) fn file_item_at(&self, point: Point) -> Option<MenuItemId> {
        self.items
            .iter()
            .find(|(_, rect)| rect.contains(point))
            .map(|(id, _)| *id)
    }

    #[cfg(test)]
    #[must_use]
    pub(super) fn item_rect(&self, id: MenuItemId) -> Option<Rectangle> {
        self.items
            .iter()
            .find(|(item, _)| *item == id)
            .map(|(_, rect)| *rect)
    }
}

#[must_use]
pub(super) fn recent_row_labels(path: &Path) -> (String, String) {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .map_or_else(
            || path.display().to_string(),
            |name| {
                Path::new(name)
                    .file_stem()
                    .and_then(|stem| stem.to_str())
                    .filter(|stem| !stem.is_empty())
                    .unwrap_or(name)
                    .to_owned()
            },
        );
    let compact = path.to_string_lossy().replace('\\', "/");
    let parts: Vec<&str> = compact.split('/').filter(|part| !part.is_empty()).collect();
    let shortened = match parts.as_slice() {
        [] => compact,
        [single] => (*single).to_owned(),
        [.., parent, file] => format!("…/{parent}/{file}"),
    };
    (name, shortened)
}

#[must_use]
pub(super) fn open_recent_metrics(rows: &[(String, String)], scale: f32) -> OpenRecentMetrics {
    let s = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    let body_pad = SUBMENU_HORIZONTAL_PADDING * s;
    let gap = 6.0 * s;
    let width = if rows.is_empty() {
        elided::measure_text("No recent projects", style::FONT_CONTROL * s, fonts::GEIST)
    } else {
        rows.iter()
            .map(|(name, path)| {
                elided::measure_text(name, style::FONT_CONTROL * s, fonts::GEIST)
                    + gap
                    + elided::measure_text(path, style::FONT_HUD * s, fonts::GEIST_MONO)
            })
            .fold(0.0_f32, f32::max)
    };
    let width = (width + body_pad).clamp(SUBMENU_MIN_WIDTH * s, SUBMENU_MAX_WIDTH * s);
    let row_height = TOP_MENU_ITEM_HEIGHT * s;
    let rows = rows.len().max(1) as f32;
    let scroll_height = (rows * row_height).min(SUBMENU_MAX_HEIGHT * s);
    OpenRecentMetrics {
        width,
        scroll_height,
        height: scroll_height + SUBMENU_VERTICAL_PADDING * s,
    }
}

#[must_use]
pub(super) fn compute_top_menu_layout(
    scale: f32,
    viewport: Size,
    file_menu_width: f32,
    metrics: OpenRecentMetrics,
) -> TopMenuLayout {
    let s = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    let item_height = TOP_MENU_ITEM_HEIGHT * s;
    let rule_height = TOP_MENU_RULE_HEIGHT * s;
    let pad = TOP_MENU_PAD * s;
    let file_x = TopMenu::File.popup_x() * s;
    let file_y = TOP_MENU_BAR_HEIGHT * s;
    let file_height = FILE_MENU_ITEM_COUNT as f32 * item_height
        + FILE_MENU_RULE_COUNT as f32 * rule_height
        + 2.0 * pad;
    let file_menu = Rectangle {
        x: file_x,
        y: file_y,
        width: file_menu_width,
        height: file_height,
    };
    let mut items = [(
        MenuItemId::NewProject,
        Rectangle {
            x: 0.0,
            y: 0.0,
            width: 0.0,
            height: 0.0,
        },
    ); FILE_MENU_ITEM_COUNT];
    let mut y = file_y + pad;
    let item_x = file_x + pad;
    let item_width = (file_menu_width - 2.0 * pad).max(0.0);
    for (index, (id, _, _)) in FILE_MENU_ITEMS.into_iter().enumerate() {
        items[index] = (
            id,
            Rectangle {
                x: item_x,
                y,
                width: item_width,
                height: item_height,
            },
        );
        y += item_height;
        if FILE_MENU_GROUP_BREAKS.contains(&index) {
            y += rule_height;
        }
    }
    let open_recent_row = items[OPEN_RECENT_INDEX].1;

    let margin = MENU_SCREEN_MARGIN * s;
    let max_y = (viewport.height - metrics.height - margin).max(margin);
    let submenu_y = (open_recent_row.y - 4.0 * s).clamp(margin, max_y);
    let right_x = file_menu.x + file_menu.width - 1.0 * s;
    let flipped = right_x + metrics.width >= viewport.width - margin;
    let submenu_x = if flipped {
        file_menu.x - metrics.width + 1.0 * s
    } else {
        right_x
    };
    let submenu = Rectangle {
        x: submenu_x,
        y: submenu_y,
        width: metrics.width,
        height: metrics.height,
    };
    let near_x = if flipped {
        submenu.x + submenu.width
    } else {
        submenu.x
    };
    let triangle = [
        Point::new(near_x, submenu.y - SAFE_TRIANGLE_VERTICAL_MARGIN * s),
        Point::new(
            near_x,
            submenu.y + submenu.height + SAFE_TRIANGLE_VERTICAL_MARGIN * s,
        ),
    ];
    TopMenuLayout {
        file_menu,
        items,
        open_recent_row,
        submenu,
        flipped,
        triangle,
    }
}

impl App {
    pub(super) fn file_menu_width(&self) -> f32 {
        let s = self.tokens.ui_scale;
        let mut widths = menu::MenuWidth::new(s);
        for (_, label, hint) in FILE_MENU_ITEMS {
            let resolved = Self::menu_hint(label, hint);
            widths.add(label, Some(resolved.as_str()), false);
        }
        widths.width()
    }

    pub(super) fn open_recent_metrics(&self) -> OpenRecentMetrics {
        let rows: Vec<(String, String)> = self
            .settings
            .recent_projects
            .iter()
            .map(|entry| recent_row_labels(&entry.path))
            .collect();
        open_recent_metrics(&rows, self.tokens.ui_scale)
    }

    pub(super) fn top_menu_layout(&self) -> TopMenuLayout {
        compute_top_menu_layout(
            self.tokens.ui_scale,
            self.viewport_size,
            self.file_menu_width(),
            self.open_recent_metrics(),
        )
    }

    pub(super) fn top_menu_bar_at(&self, point: Point) -> Option<TopMenu> {
        let s = self.tokens.ui_scale;
        let top = TOP_MENU_BAR_HEIGHT * s;
        let first = TopMenu::File.popup_x() * s;
        let edit = TopMenu::Edit.popup_x() * s;
        let view = TopMenu::View.popup_x() * s;
        let end = view + 42.0 * s;
        if point.y < 0.0 || point.y > top {
            return None;
        }
        if (first - s..edit).contains(&point.x) {
            Some(TopMenu::File)
        } else if (edit..view).contains(&point.x) {
            Some(TopMenu::Edit)
        } else if (view..=end).contains(&point.x) {
            Some(TopMenu::View)
        } else {
            None
        }
    }

    fn reset_submenu_state(&mut self) {
        self.submenu_open = None;
        self.safe_triangle = None;
        self.pending_parent_hover = None;
        self.cancel_submenu_timer();
    }

    pub(super) fn activate_top_menu(&mut self, menu: TopMenu) {
        self.browser.set_options_closed();
        self.active_menu = Some(menu);
        self.reset_submenu_state();
    }

    pub(super) fn close_top_menu(&mut self) {
        self.active_menu = None;
        self.reset_submenu_state();
    }

    pub(super) fn cancel_submenu_timer(&mut self) {
        self.submenu_timer_pending = false;
        self.submenu_timer_gen = self.submenu_timer_gen.wrapping_add(1);
        if self.submenu_timer_gen == 0 {
            self.submenu_timer_gen = 1;
        }
    }

    pub(super) fn dismiss_top_menu(&mut self) {
        if self.submenu_open.is_some() {
            self.submenu_open = None;
            self.safe_triangle = None;
            self.pending_parent_hover = None;
            self.cancel_submenu_timer();
        } else {
            self.close_top_menu();
        }
    }

    pub(super) fn toggle_top_menu(&mut self, menu: TopMenu) {
        if self.active_menu == Some(menu) {
            self.close_top_menu();
        } else {
            self.activate_top_menu(menu);
        }
    }

    pub(super) fn hover_top_menu(&mut self, menu: TopMenu) {
        if self.active_menu.is_some() && self.active_menu != Some(menu) {
            self.activate_top_menu(menu);
        }
    }

    pub(super) fn open_recent_submenu_at(&mut self, position: Point) {
        if self.active_menu != Some(TopMenu::File) {
            return;
        }
        let layout = self.top_menu_layout();
        self.cancel_submenu_timer();
        self.pending_parent_hover = None;
        self.submenu_open = Some(SubmenuId::OpenRecent);
        self.safe_triangle = Some(layout.triangle(position));
    }

    pub(super) fn handle_submenu_grace_elapsed(&mut self, generation: u64) {
        if !self.submenu_timer_pending
            || generation != self.submenu_timer_gen
            || self.submenu_open.is_none()
        {
            return;
        }
        self.submenu_timer_pending = false;
        self.submenu_open = None;
        self.safe_triangle = None;
    }

    pub(super) fn handle_top_menu_cursor(&mut self, position: Point) -> Task<Message> {
        self.cursor_pos = position;
        let Some(active) = self.active_menu else {
            return Task::none();
        };
        if let Some(hovered) = self.top_menu_bar_at(position)
            && hovered != active
        {
            self.activate_top_menu(hovered);
            return Task::none();
        }
        if active != TopMenu::File {
            return Task::none();
        }
        let layout = self.top_menu_layout();
        let on_row = layout.open_recent_row.contains(position);
        if on_row {
            self.cancel_submenu_timer();
            self.pending_parent_hover = None;
            self.submenu_open = Some(SubmenuId::OpenRecent);
            let triangle = match self.safe_triangle {
                Some(triangle) => triangle.advance_toward_submenu(position, layout.near_x()),
                None => layout.triangle(position),
            };
            // While hovering the parent row the apex tracks the cursor directly.
            self.safe_triangle = Some(triangle.with_anchor(position));
            return Task::none();
        }
        if self.submenu_open != Some(SubmenuId::OpenRecent) {
            self.pending_parent_hover = layout.file_item_at(position);
            return Task::none();
        }
        if layout.submenu.contains(position) {
            self.cancel_submenu_timer();
            self.pending_parent_hover = None;
            if self.safe_triangle.is_none() {
                self.safe_triangle = Some(layout.triangle(position));
            }
            return Task::none();
        }
        if let Some(triangle) = self.safe_triangle
            && triangle.contains(position)
        {
            self.cancel_submenu_timer();
            self.pending_parent_hover = None;
            self.safe_triangle = Some(triangle.advance_toward_submenu(position, layout.near_x()));
            return Task::none();
        }
        self.pending_parent_hover = layout.file_item_at(position);
        if self.submenu_timer_pending {
            return Task::none();
        }
        self.submenu_timer_pending = true;
        let generation = self.submenu_timer_gen;
        Task::perform(
            async move {
                tokio::time::sleep(SUBMENU_GRACE).await;
            },
            move |()| Message::SubmenuGraceElapsed { generation },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{
        OpenRecentMetrics, TopMenuLayout, compute_top_menu_layout, point_in_safe_triangle,
        recent_row_labels,
    };
    use iced::{Point, Size};

    #[test]
    fn point_in_safe_triangle_accepts_inside_and_boundary_and_rejects_outside() {
        let points = [
            Point::new(100.0, 50.0),
            Point::new(300.0, 0.0),
            Point::new(300.0, 100.0),
        ];
        assert!(point_in_safe_triangle(Point::new(200.0, 50.0), &points));
        assert!(point_in_safe_triangle(Point::new(300.0, 50.0), &points));
        assert!(point_in_safe_triangle(Point::new(200.0, 25.0), &points));
        assert!(!point_in_safe_triangle(Point::new(100.0, 140.0), &points));
        assert!(!point_in_safe_triangle(Point::new(310.0, 50.0), &points));
        assert!(!point_in_safe_triangle(Point::new(50.0, 50.0), &points));
    }

    fn layout_for(viewport: Size) -> TopMenuLayout {
        compute_top_menu_layout(
            1.0,
            viewport,
            180.0,
            OpenRecentMetrics {
                width: 300.0,
                scroll_height: 120.0,
                height: 128.0,
            },
        )
    }

    #[test]
    fn open_recent_layout_offsets_flips_and_mirrors_safe_triangle() {
        let right = layout_for(Size::new(1280.0, 800.0));
        assert!(!right.flipped);
        assert_eq!(right.file_menu.x, 6.0);
        assert_eq!(
            right.submenu.x,
            right.file_menu.x + right.file_menu.width - 1.0
        );
        assert_eq!(right.open_recent_row.y, right.submenu.y + 4.0);
        assert_eq!(
            right.triangle,
            [
                Point::new(right.submenu.x, right.submenu.y - 6.0),
                Point::new(
                    right.submenu.x,
                    right.submenu.y + right.submenu.height + 6.0
                ),
            ]
        );
        let row_anchor = Point::new(170.0, right.open_recent_row.y + 12.0);
        let right_triangle = right.triangle(row_anchor);
        assert_eq!(right_triangle.points[0], right_triangle.anchor);
        assert!(
            right_triangle.contains(Point::new(right.submenu.x - 10.0, right.submenu.y + 10.0))
        );

        let left = layout_for(Size::new(480.0, 800.0));
        assert!(left.flipped);
        assert_eq!(left.submenu.x + left.submenu.width, left.file_menu.x + 1.0);
        assert_eq!(
            left.triangle,
            [
                Point::new(left.submenu.x + left.submenu.width, left.submenu.y - 6.0),
                Point::new(
                    left.submenu.x + left.submenu.width,
                    left.submenu.y + left.submenu.height + 6.0
                ),
            ]
        );
        let left_triangle = left.triangle(Point::new(50.0, left.open_recent_row.y + 12.0));
        assert!(left_triangle.contains(Point::new(
            left.submenu.x + left.submenu.width + 13.0,
            left.submenu.y + 20.0
        )));
        assert!(!left_triangle.contains(Point::new(
            50.0,
            left.submenu.y + left.submenu.height + 80.0
        )));
    }

    #[test]
    fn open_recent_layout_clamps_vertically_and_recovers_from_small_viewports() {
        let viewport = Size::new(1280.0, 180.0);
        let layout = layout_for(viewport);
        assert_eq!(layout.submenu.y, 46.0);
        assert_eq!(layout.submenu.y + layout.submenu.height, 174.0);
    }

    #[test]
    fn recent_labels_use_project_name_and_shortened_path() {
        let (name, path) = recent_row_labels(std::path::Path::new(
            "/Users/editor/Projects/Film/cut.kerframe.json",
        ));
        assert_eq!(name, "cut.kerframe");
        assert_eq!(path, "…/Film/cut.kerframe.json");
        let (name, path) = recent_row_labels(std::path::Path::new("short.json"));
        assert_eq!(name, "short");
        assert_eq!(path, "short.json");
    }
    #[test]
    fn open_recent_metrics_cap_width_and_scroll_height() {
        let rows: Vec<(String, String)> = (0..20)
            .map(|index| {
                (
                    format!("very_long_project_name_{index}_that_exceeds_the_cap"),
                    format!("/Users/editor/Projects/Film/cut_{index}.kerframe.json"),
                )
            })
            .collect();
        let metrics = super::open_recent_metrics(&rows, 1.0);
        assert_eq!(metrics.width, super::SUBMENU_MAX_WIDTH);
        assert_eq!(metrics.scroll_height, super::SUBMENU_MAX_HEIGHT);
        assert_eq!(metrics.height, super::SUBMENU_MAX_HEIGHT + 8.0);
        let empty = super::open_recent_metrics(&[], 1.0);
        assert!(empty.width >= super::SUBMENU_MIN_WIDTH);
        assert_eq!(empty.scroll_height, super::TOP_MENU_ITEM_HEIGHT);
    }
}
