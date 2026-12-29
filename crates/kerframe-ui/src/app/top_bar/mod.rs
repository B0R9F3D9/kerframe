//! Top menu bar geometry, hover state machine and the cascading `Open Recent` submenu,
//! plus track-header view widgets.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use crate::app::App;
use crate::app::Message;
use iced::Task;
use iced::widget::{button, canvas, column, container, row, space, text, text_input};
use iced::{Alignment, Element, Fill, Length, Point, Rectangle, Size, Theme, mouse};
use kerframe_core::{PropertyChange as P, TrackColor as C, TrackId, TrackKind, TrackKind as K};
use kerframe_design::fonts;
use kerframe_design::style;
use kerframe_design::style::button_ghost;
use kerframe_design::style::panel_container;
use kerframe_design::theme::HexColor;
use kerframe_design::theme::ThemeTokens;
pub(in crate::app) use kerframe_design::widgets::controls::FOOTER_HEIGHT;
use kerframe_design::widgets::elided;
use kerframe_design::widgets::menu;
use kerframe_session::playback::preview_control::{
    ActiveInteractiveEdit, InteractiveEditKind, PreviewController,
};

pub(crate) const TOP_MENU_BAR_HEIGHT: f32 = 36.0;
pub(crate) const TOP_MENU_PAD: f32 = 4.0;
pub(crate) const TOP_MENU_RULE_HEIGHT: f32 = 9.0;
pub(crate) const TOP_MENU_ITEM_HEIGHT: f32 = style::CONTROL_HEIGHT;
pub(crate) const OPEN_RECENT_INDEX: usize = 2;
pub(crate) const FILE_MENU_ITEM_COUNT: usize = 10;
pub(crate) const FILE_MENU_RULE_COUNT: usize = 3;
pub(crate) const SUBMENU_MAX_WIDTH: f32 = 320.0;
pub(crate) const SUBMENU_MIN_WIDTH: f32 = 152.0;
pub(crate) const SUBMENU_MAX_HEIGHT: f32 = 260.0;
pub(crate) const SUBMENU_HORIZONTAL_PADDING: f32 = 24.0;
const SUBMENU_VERTICAL_PADDING: f32 = 8.0;
const SAFE_TRIANGLE_VERTICAL_MARGIN: f32 = 6.0;
const MENU_SCREEN_MARGIN: f32 = 6.0;
pub(crate) const SUBMENU_GRACE: Duration = Duration::from_millis(190);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TopMenu {
    File,
    Edit,
    View,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SubmenuId {
    OpenRecent,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MenuItemId {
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
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::File => "File",
            Self::Edit => "Edit",
            Self::View => "View",
        }
    }

    #[must_use]
    pub(crate) const fn popup_x(self) -> f32 {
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
pub(crate) struct SafeTriangle {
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
    pub(crate) fn contains(&self, point: Point) -> bool {
        point_in_safe_triangle(point, &self.points)
    }

    #[must_use]
    pub(crate) fn advance_toward_submenu(self, point: Point, near_x: f32) -> Self {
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
pub(crate) fn point_in_safe_triangle(point: Point, points: &[Point; 3]) -> bool {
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
pub(crate) struct OpenRecentMetrics {
    pub width: f32,
    pub scroll_height: f32,
    pub height: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct TopMenuLayout {
    pub file_menu: Rectangle,
    pub items: [(MenuItemId, Rectangle); FILE_MENU_ITEM_COUNT],
    pub open_recent_row: Rectangle,
    pub submenu: Rectangle,
    pub flipped: bool,
    pub triangle: [Point; 2],
}

impl TopMenuLayout {
    #[must_use]
    pub(crate) fn near_x(&self) -> f32 {
        if self.flipped {
            self.submenu.x + self.submenu.width
        } else {
            self.submenu.x
        }
    }

    #[must_use]
    pub(crate) fn triangle(&self, anchor: Point) -> SafeTriangle {
        SafeTriangle::new(anchor, self.triangle[0], self.triangle[1])
    }

    #[must_use]
    pub(crate) fn file_item_at(&self, point: Point) -> Option<MenuItemId> {
        self.items
            .iter()
            .find(|(_, rect)| rect.contains(point))
            .map(|(id, _)| *id)
    }

    #[cfg(test)]
    #[must_use]
    pub(crate) fn item_rect(&self, id: MenuItemId) -> Option<Rectangle> {
        self.items
            .iter()
            .find(|(item, _)| *item == id)
            .map(|(_, rect)| *rect)
    }
}

#[must_use]
pub(crate) fn recent_row_labels(path: &Path) -> (String, String) {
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
pub(crate) fn open_recent_metrics(rows: &[(String, String)], scale: f32) -> OpenRecentMetrics {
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
pub(crate) fn compute_top_menu_layout(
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
    pub(crate) fn file_menu_width(&self) -> f32 {
        let s = self.tokens.ui_scale;
        let mut widths = menu::MenuWidth::new(s);
        for (_, label, hint) in FILE_MENU_ITEMS {
            let resolved = Self::menu_hint(label, hint);
            widths.add(label, Some(resolved.as_str()), false);
        }
        widths.width()
    }

    pub(crate) fn open_recent_metrics(&self) -> OpenRecentMetrics {
        let rows: Vec<(String, String)> = self
            .settings
            .recent_projects
            .iter()
            .map(|entry| recent_row_labels(&entry.path))
            .collect();
        open_recent_metrics(&rows, self.tokens.ui_scale)
    }

    pub(crate) fn top_menu_layout(&self) -> TopMenuLayout {
        compute_top_menu_layout(
            self.tokens.ui_scale,
            self.viewport_size,
            self.file_menu_width(),
            self.open_recent_metrics(),
        )
    }

    pub(crate) fn top_menu_bar_at(&self, point: Point) -> Option<TopMenu> {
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

    pub(crate) fn activate_top_menu(&mut self, menu: TopMenu) {
        self.browser.set_options_closed();
        self.active_menu = Some(menu);
        self.reset_submenu_state();
    }

    pub(crate) fn close_top_menu(&mut self) {
        self.active_menu = None;
        self.reset_submenu_state();
    }

    pub(crate) fn cancel_submenu_timer(&mut self) {
        self.submenu_timer_pending = false;
        self.submenu_timer_gen = self.submenu_timer_gen.wrapping_add(1);
        if self.submenu_timer_gen == 0 {
            self.submenu_timer_gen = 1;
        }
    }

    pub(crate) fn dismiss_top_menu(&mut self) {
        if self.submenu_open.is_some() {
            self.submenu_open = None;
            self.safe_triangle = None;
            self.pending_parent_hover = None;
            self.cancel_submenu_timer();
        } else {
            self.close_top_menu();
        }
    }

    pub(crate) fn toggle_top_menu(&mut self, menu: TopMenu) {
        if self.active_menu == Some(menu) {
            self.close_top_menu();
        } else {
            self.activate_top_menu(menu);
        }
    }

    pub(crate) fn hover_top_menu(&mut self, menu: TopMenu) {
        if self.active_menu.is_some() && self.active_menu != Some(menu) {
            self.activate_top_menu(menu);
        }
    }

    pub(crate) fn open_recent_submenu_at(&mut self, position: Point) {
        if self.active_menu != Some(TopMenu::File) {
            return;
        }
        let layout = self.top_menu_layout();
        self.cancel_submenu_timer();
        self.pending_parent_hover = None;
        self.submenu_open = Some(SubmenuId::OpenRecent);
        self.safe_triangle = Some(layout.triangle(position));
    }

    pub(crate) fn handle_submenu_grace_elapsed(&mut self, generation: u64) {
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

    pub(crate) fn handle_top_menu_cursor(&mut self, position: Point) -> Task<Message> {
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
mod tests;

pub(in crate::app) const HEADERS_WIDTH: f32 = 206.0;
const GAIN_SLIDER_WIDTH: f32 = 112.0;
const GAIN_SLIDER_HEIGHT: f32 = 18.0;

pub(in crate::app) fn track_name_input_id(track_id: &TrackId) -> iced::widget::Id {
    iced::widget::Id::from(format!("track-name:{}", track_id.as_str()))
}

fn gain_db_label(value: f32) -> String {
    if value <= -95.5 {
        "-96 dB".to_owned()
    } else if value.round() == 0.0 {
        "0 dB".to_owned()
    } else {
        format!("{value:+.0} dB")
    }
}

struct RenameFocusArea<'a> {
    content: Element<'a, Message>,
    target_id: iced::widget::Id,
    on_focus: Message,
    on_blur: Message,
}

struct FocusProbe<'a> {
    target: &'a iced::widget::Id,
    focused: bool,
}

impl iced::advanced::widget::Operation for FocusProbe<'_> {
    fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn iced::advanced::widget::Operation)) {
        operate(self);
    }

    fn focusable(
        &mut self,
        id: Option<&iced::widget::Id>,
        _bounds: Rectangle,
        state: &mut dyn iced::advanced::widget::operation::Focusable,
    ) {
        if id == Some(self.target) {
            self.focused = state.is_focused();
        }
    }
}

impl<'a> iced::advanced::Widget<Message, Theme, iced::Renderer> for RenameFocusArea<'a> {
    fn tag(&self) -> iced::advanced::widget::tree::Tag {
        iced::advanced::widget::tree::Tag::stateless()
    }

    fn state(&self) -> iced::advanced::widget::tree::State {
        iced::advanced::widget::tree::State::None
    }

    fn children(&self) -> Vec<iced::advanced::widget::Tree> {
        vec![iced::advanced::widget::Tree::new(&self.content)]
    }

    fn diff(&self, tree: &mut iced::advanced::widget::Tree) {
        tree.diff_children(std::slice::from_ref(&self.content));
    }

    fn size(&self) -> Size<Length> {
        self.content.as_widget().size()
    }

    fn layout(
        &mut self,
        tree: &mut iced::advanced::widget::Tree,
        renderer: &iced::Renderer,
        limits: &iced::advanced::layout::Limits,
    ) -> iced::advanced::layout::Node {
        self.content
            .as_widget_mut()
            .layout(&mut tree.children[0], renderer, limits)
    }

    fn operate(
        &mut self,
        tree: &mut iced::advanced::widget::Tree,
        layout: iced::advanced::Layout<'_>,
        renderer: &iced::Renderer,
        operation: &mut dyn iced::advanced::widget::Operation,
    ) {
        self.content
            .as_widget_mut()
            .operate(&mut tree.children[0], layout, renderer, operation);
    }

    fn update(
        &mut self,
        tree: &mut iced::advanced::widget::Tree,
        event: &iced::Event,
        layout: iced::advanced::Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &iced::Renderer,
        clipboard: &mut dyn iced::advanced::Clipboard,
        shell: &mut iced::advanced::Shell<'_, Message>,
        viewport: &Rectangle,
    ) {
        let observe_focus = matches!(
            event,
            iced::Event::Mouse(mouse::Event::ButtonPressed(_) | mouse::Event::ButtonReleased(_))
                | iced::Event::Keyboard(_)
                | iced::Event::Window(iced::window::Event::Unfocused)
        );
        let focus_state = |content: &mut Element<'_, Message>,
                           tree: &mut iced::advanced::widget::Tree| {
            let mut probe = FocusProbe {
                target: &self.target_id,
                focused: false,
            };
            content
                .as_widget_mut()
                .operate(&mut tree.children[0], layout, renderer, &mut probe);
            probe.focused
        };
        let before = observe_focus && focus_state(&mut self.content, tree);
        self.content.as_widget_mut().update(
            &mut tree.children[0],
            event,
            layout,
            cursor,
            renderer,
            clipboard,
            shell,
            viewport,
        );
        let mut after = observe_focus && focus_state(&mut self.content, tree);
        let outside_press = matches!(event, iced::Event::Mouse(mouse::Event::ButtonPressed(_)))
            && cursor.position_over(layout.bounds()).is_none();
        let window_unfocused = matches!(event, iced::Event::Window(iced::window::Event::Unfocused));
        if after && (outside_press || window_unfocused) {
            let mut unfocus = iced::advanced::widget::operation::focusable::unfocus::<()>();
            self.content.as_widget_mut().operate(
                &mut tree.children[0],
                layout,
                renderer,
                &mut unfocus,
            );
            after = false;
        }
        if !before && after {
            shell.publish(self.on_focus.clone());
        } else if before && !after {
            shell.publish(self.on_blur.clone());
        }
    }

    fn mouse_interaction(
        &self,
        tree: &iced::advanced::widget::Tree,
        layout: iced::advanced::Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &iced::Renderer,
    ) -> mouse::Interaction {
        self.content.as_widget().mouse_interaction(
            &tree.children[0],
            layout,
            cursor,
            viewport,
            renderer,
        )
    }

    fn draw(
        &self,
        tree: &iced::advanced::widget::Tree,
        renderer: &mut iced::Renderer,
        theme: &Theme,
        style: &iced::advanced::renderer::Style,
        layout: iced::advanced::Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        self.content.as_widget().draw(
            &tree.children[0],
            renderer,
            theme,
            style,
            layout,
            cursor,
            viewport,
        );
    }

    fn overlay<'b>(
        &'b mut self,
        tree: &'b mut iced::advanced::widget::Tree,
        layout: iced::advanced::Layout<'b>,
        renderer: &iced::Renderer,
        viewport: &Rectangle,
        translation: iced::Vector,
    ) -> Option<iced::advanced::overlay::Element<'b, Message, Theme, iced::Renderer>> {
        self.content.as_widget_mut().overlay(
            &mut tree.children[0],
            layout,
            renderer,
            viewport,
            translation,
        )
    }
}

fn tracked_rename_input<'a>(
    content: Element<'a, Message>,
    target_id: iced::widget::Id,
    track_id: &TrackId,
) -> Element<'a, Message> {
    Element::new(RenameFocusArea {
        content,
        target_id,
        on_focus: Message::RenameFocus {
            track_id: track_id.clone(),
            focused: true,
        },
        on_blur: Message::RenameFocus {
            track_id: track_id.clone(),
            focused: false,
        },
    })
}

struct GainSliderProgram {
    track_id: TrackId,
    value: f32,
    tokens: ThemeTokens,
    controller: Arc<PreviewController>,
    identity: u64,
    revision: u64,
    on_preview: Arc<dyn Fn(&TrackId, f32) + Send + Sync>,
    on_cancel: Arc<dyn Fn(&TrackId) + Send + Sync>,
}

#[derive(Default)]
struct GainSliderState {
    track_id: Option<TrackId>,
    drag: Option<f32>,
    origin: Option<f32>,
    pending: Option<Point>,
    token: Option<ActiveInteractiveEdit>,
}

impl GainSliderProgram {
    fn sync_state(&self, state: &mut GainSliderState) {
        if state.track_id.as_ref() != Some(&self.track_id) {
            if let Some(token) = state.token.take() {
                self.controller.finish_move_edit(token, false);
                (self.on_cancel)(&self.track_id);
            }
            *state = GainSliderState {
                track_id: Some(self.track_id.clone()),
                ..GainSliderState::default()
            };
        }
    }

    fn value_at(&self, bounds: Rectangle, position: Point) -> f32 {
        let scale = self.tokens.ui_scale;
        let rail_left = bounds.x + 2. * scale;
        let rail_width = 54. * scale;
        let ratio = ((position.x - rail_left) / rail_width.max(1.0)).clamp(0., 1.);
        -96. + ratio * 120.
    }

    fn apply_pending(&self, state: &mut GainSliderState, bounds: Rectangle) {
        let Some(position) = state.pending.take() else {
            return;
        };
        let value = self.value_at(bounds, position);
        let current = state.drag.unwrap_or(self.value);
        if (value - current).abs() > 0.01 {
            state.drag = Some(value);
            (self.on_preview)(&self.track_id, value);
        }
    }
}

impl canvas::Program<Message> for GainSliderProgram {
    type State = GainSliderState;

    fn update(
        &self,
        state: &mut Self::State,
        event: &canvas::Event,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> Option<canvas::Action<Message>> {
        self.sync_state(state);
        match event {
            canvas::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
                let position = cursor.position_in(bounds)?;
                let token = self.controller.begin_interactive_edit(
                    InteractiveEditKind::TrackGainDrag,
                    self.identity,
                    self.revision,
                );
                state.token = self.controller.is_edit_active(token).then_some(token);
                state.origin = Some(self.value);
                state.drag = Some(self.value);
                state.pending = Some(Point::new(bounds.x + position.x, bounds.y + position.y));
                Some(canvas::Action::request_redraw().and_capture())
            }
            canvas::Event::Mouse(mouse::Event::CursorMoved { position })
                if state.drag.is_some() =>
            {
                state.pending = Some(*position);
                Some(canvas::Action::request_redraw().and_capture())
            }
            canvas::Event::Window(iced::window::Event::RedrawRequested(_)) => {
                self.apply_pending(state, bounds);
                None
            }
            canvas::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) => {
                let mut value = state.drag.take()?;
                if let Some(pending) = state.pending.take() {
                    let computed = self.value_at(bounds, pending);
                    if (computed - value).abs() > 0.01 {
                        value = computed;
                        (self.on_preview)(&self.track_id, value);
                    }
                }
                let origin = state.origin.take().unwrap_or(self.value);
                let token = state.token.take();
                if (value - origin).abs() > 0.01 {
                    if let Some(token) = token {
                        self.controller.finish_move_edit(token, false);
                    }
                    return Some(
                        canvas::Action::publish(Message::CommitTrackGain {
                            track_id: self.track_id.clone(),
                            gain_db: value,
                        })
                        .and_capture(),
                    );
                }
                (self.on_cancel)(&self.track_id);
                if let Some(token) = token {
                    self.controller.finish_move_edit(token, false);
                }
                Some(canvas::Action::request_redraw().and_capture())
            }
            canvas::Event::Keyboard(iced::keyboard::Event::KeyPressed {
                key: iced::keyboard::Key::Named(iced::keyboard::key::Named::Escape),
                ..
            })
            | canvas::Event::Window(iced::window::Event::Unfocused)
                if state.drag.is_some() || state.origin.is_some() =>
            {
                state.drag = None;
                state.origin = None;
                state.pending = None;
                (self.on_cancel)(&self.track_id);
                if let Some(token) = state.token.take() {
                    self.controller.finish_move_edit(token, false);
                }
                Some(canvas::Action::request_redraw().and_capture())
            }
            _ => None,
        }
    }

    fn mouse_interaction(
        &self,
        state: &Self::State,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> mouse::Interaction {
        if state.drag.is_some() || cursor.is_over(bounds) {
            mouse::Interaction::ResizingHorizontally
        } else {
            mouse::Interaction::None
        }
    }

    fn draw(
        &self,
        state: &Self::State,
        renderer: &iced::Renderer,
        _theme: &Theme,
        bounds: Rectangle,
        _cursor: mouse::Cursor,
    ) -> Vec<canvas::Geometry> {
        let mut frame = canvas::Frame::new(renderer, bounds.size());
        let scale = self.tokens.ui_scale;
        let value = state
            .drag
            .or_else(|| state.track_id.as_ref().map(|_| self.value))
            .unwrap_or(self.value);
        let ratio = ((value + 96.) / 120.).clamp(0., 1.);
        let rail_left = 2. * scale;
        let rail_width = 54. * scale;
        let center_y = bounds.height * 0.5;
        frame.fill_rectangle(
            Point::new(rail_left, center_y - 1.5 * scale),
            Size::new(rail_width, 3. * scale),
            self.tokens.ui.bg_hover.to_iced(),
        );
        frame.fill_rectangle(
            Point::new(rail_left, center_y - 1.5 * scale),
            Size::new(rail_width * ratio, 3. * scale),
            self.tokens.ui.accent.to_iced(),
        );
        let handle = canvas::Path::circle(
            Point::new(rail_left + rail_width * ratio, center_y),
            self.tokens.metrics.radius_sm * scale,
        );
        frame.fill(&handle, self.tokens.ui.accent.to_iced());
        let text = gain_db_label(value);
        let mut label = canvas::Text::from(text);
        let line_height = style::FONT_HUD * scale * 1.2;
        label.position = Point::new(60. * scale, ((bounds.height - line_height) * 0.5).max(0.0));
        label.size = (style::FONT_HUD * scale).into();
        label.font = fonts::GEIST_MONO;
        label.color = if state.drag.is_some() {
            self.tokens.ui.text_primary.to_iced()
        } else {
            self.tokens.ui.text_secondary.to_iced()
        };
        frame.fill_text(label);
        vec![frame.into_geometry()]
    }
}

struct HeightHandleProgram {
    track_id: TrackId,
    height: f32,
    tokens: ThemeTokens,
}

#[derive(Default)]
struct HeightHandleState {
    drag: Option<(f32, f32)>,
    preview: Option<f32>,
    hovered: bool,
}

impl canvas::Program<Message> for HeightHandleProgram {
    type State = HeightHandleState;

    fn update(
        &self,
        state: &mut Self::State,
        event: &canvas::Event,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> Option<canvas::Action<Message>> {
        let scale = if self.tokens.ui_scale > 0.0 {
            self.tokens.ui_scale
        } else {
            1.0
        };
        match event {
            canvas::Event::Mouse(mouse::Event::CursorMoved { position }) => {
                if let Some((start_y, start_height)) = state.drag {
                    let next = (start_height + (position.y - start_y) / scale).clamp(36.0, 180.0);
                    state.preview = Some(next);
                    return Some(canvas::Action::request_redraw().and_capture());
                }
                let hovered = cursor.is_over(bounds);
                if hovered != state.hovered {
                    state.hovered = hovered;
                    return Some(canvas::Action::request_redraw());
                }
                None
            }
            canvas::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
                let position = cursor.position_over(bounds)?;
                state.drag = Some((position.y, self.height));
                state.preview = Some(self.height);
                Some(canvas::Action::request_redraw().and_capture())
            }
            canvas::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) => {
                let (start_y, start_height) = state.drag.take()?;
                let final_height = match cursor.position() {
                    Some(position) => {
                        (start_height + (position.y - start_y) / scale).clamp(36.0, 180.0)
                    }
                    None => state.preview.unwrap_or(start_height).clamp(36.0, 180.0),
                };
                state.preview = None;
                if (final_height - self.height).abs() > 0.5 {
                    return Some(
                        canvas::Action::publish(Message::SetTrackHeight {
                            track_id: self.track_id.clone(),
                            height: final_height,
                        })
                        .and_capture(),
                    );
                }
                Some(canvas::Action::request_redraw().and_capture())
            }
            canvas::Event::Keyboard(iced::keyboard::Event::KeyPressed {
                key: iced::keyboard::Key::Named(iced::keyboard::key::Named::Escape),
                ..
            })
            | canvas::Event::Window(iced::window::Event::Unfocused)
                if state.drag.is_some() =>
            {
                state.drag = None;
                state.preview = None;
                Some(canvas::Action::request_redraw().and_capture())
            }
            _ => None,
        }
    }

    fn mouse_interaction(
        &self,
        state: &Self::State,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> mouse::Interaction {
        if state.drag.is_some() || state.hovered || cursor.is_over(bounds) {
            mouse::Interaction::ResizingVertically
        } else {
            mouse::Interaction::None
        }
    }

    fn draw(
        &self,
        state: &Self::State,
        renderer: &iced::Renderer,
        _theme: &Theme,
        bounds: Rectangle,
        _cursor: mouse::Cursor,
    ) -> Vec<canvas::Geometry> {
        let mut frame = canvas::Frame::new(renderer, bounds.size());
        let active = state.drag.is_some() || state.hovered;
        let thickness = self.tokens.metrics.border_width * if active { 2.0 } else { 1.0 };
        frame.fill_rectangle(
            Point::new(0.0, (bounds.height - thickness).max(0.0)),
            Size::new(bounds.width, thickness),
            if active {
                self.tokens.ui.border_strong.to_iced()
            } else {
                self.tokens.ui.border_subtle.to_iced()
            },
        );
        if let Some(preview) = state.preview
            && state.drag.is_some()
        {
            let scale = if self.tokens.ui_scale > 0.0 {
                self.tokens.ui_scale
            } else {
                1.0
            };
            let label = format!("{preview:.0} px");
            let box_size = Size::new(54. * scale, 16. * scale);
            let x = (bounds.width - box_size.width - 2. * scale).max(0.0);
            let y = -(box_size.height + 2. * scale);
            frame.fill_rectangle(
                Point::new(x, y),
                box_size,
                self.tokens.nle.badge_bg.to_iced(),
            );
            let mut text = canvas::Text::from(label);
            text.position = Point::new(x + 4. * scale, y + 2. * scale);
            text.size = (style::FONT_HUD * scale).into();
            text.font = fonts::GEIST_MONO;
            text.color = self.tokens.ui.text_primary.to_iced();
            frame.fill_text(text);
        }
        vec![frame.into_geometry()]
    }
}

impl App {
    pub(in crate::app) fn headers_width(&self) -> f32 {
        HEADERS_WIDTH * self.tokens.ui_scale
    }

    pub(in crate::app) fn headers_footer(&self) -> Element<'_, Message> {
        let s = self.tokens.ui_scale;
        container(
            row![
                self.compact_button("+ Video", false, Message::AddTrack(TrackKind::Video)),
                self.compact_button("+ Audio", false, Message::AddTrack(TrackKind::Audio)),
                self.compact_button("+ Text", false, Message::AddTrack(TrackKind::OverlayText)),
            ]
            .spacing(3. * s)
            .align_y(Alignment::Center),
        )
        .width(Fill)
        .padding([4. * s, 5. * s])
        .style(|_| container::Style {
            background: Some(self.tokens.ui.bg_panel.to_iced().into()),
            ..panel_container(&self.tokens)
        })
        .into()
    }

    pub(in crate::app) fn headers(&self) -> Element<'_, Message> {
        let viewport = self
            .with_track_heights(&self.timeline_view.viewport(1.0))
            .without_ruler();
        let layout = crate::panes::timeline::TrackLayout::new(&viewport, self.tokens.ui_scale);
        let s = layout.scale;
        let mut rows = column![];
        let palette = [
            (C::Blue, self.tokens.nle.track_color_blue),
            (C::Teal, self.tokens.nle.track_color_teal),
            (C::Green, self.tokens.nle.track_color_green),
            (C::Yellow, self.tokens.nle.track_color_yellow),
            (C::Orange, self.tokens.nle.track_color_orange),
            (C::Purple, self.tokens.nle.track_color_purple),
            (C::Red, self.tokens.nle.track_color_red),
            (C::Gray, self.tokens.nle.track_color_gray),
        ];
        let project = self.snapshot.project();
        for track_index in crate::panes::timeline::display_order(project) {
            rows = rows.push(self.track_header_row(track_index, &layout, &palette, s));
        }
        container(rows)
            .clip(true)
            .width(Length::Fixed(self.headers_width()))
            .height(Fill)
            .style(|_| container::Style {
                background: Some(self.tokens.ui.bg_panel.to_iced().into()),
                ..panel_container(&self.tokens)
            })
            .into()
    }

    fn track_header_row<'a>(
        &'a self,
        track_index: usize,
        layout: &crate::panes::timeline::TrackLayout,
        palette: &[(C, HexColor); 8],
        s: f32,
    ) -> Element<'a, Message> {
        let project = self.snapshot.project();
        let t = &project.timeline.tracks[track_index];
        let prefix = match t.kind {
            K::Video => "V",
            K::Audio => "A",
            K::OverlayText => "T",
        };
        let count = project.timeline.tracks[..=track_index]
            .iter()
            .filter(|track| track.kind == t.kind)
            .count();
        let (marker, next) = self.track_header_palette(t, palette);
        let name = self
            .rename
            .as_ref()
            .filter(|(k, _)| k == &t.id)
            .map_or(t.name.as_str(), |(_, v)| v);
        let row_height = layout.track_height_at(track_index);
        let handle_height = 4. * s;
        let header_height = (row_height - handle_height).max(0.0);
        let compact = header_height < 44. * s;
        let input = self.track_name_editor(t, name, s);
        let input = tracked_rename_input(input, track_name_input_id(&t.id), &t.id);
        let color_marker = container(space())
            .width(Length::Fixed(3. * s))
            .height(Length::Fixed(16. * s))
            .style(move |_| container::Style {
                background: Some(marker.to_iced().into()),
                ..container::Style::default()
            })
            .into();
        let has_fx = !t.audio_effects.is_empty() || t.ducking.is_some();
        let fx = container(
            text(if has_fx { "fx" } else { "" })
                .size(style::FONT_HUD * s)
                .font(fonts::GEIST_MONO)
                .color(self.tokens.ui.warning.to_iced()),
        )
        .width(Length::Fixed(14. * s))
        .align_x(Alignment::Center)
        .into();
        let id_button = self.track_id_button(t, format!("{prefix}{count}"), marker, next, s);
        let lock = self.compact_button(
            "L",
            t.locked,
            Message::Property(Box::new(P::TrackLocked {
                track_id: t.id.clone(),
                locked: !t.locked,
            })),
        );
        let (audio_buttons, gain) = self.track_audio_controls(t, compact, s);
        let header = self.track_header_cell(TrackHeaderParts {
            track: t,
            color_marker,
            id_button,
            input,
            fx,
            lock,
            audio_buttons,
            gain,
            compact,
            header_height,
            s,
        });
        let handle = self.track_height_handle(t, handle_height);
        let divider = if layout.track_heights.divider(track_index) {
            2. * s
        } else {
            0.
        };
        let rule = container(space())
            .height(divider)
            .width(Fill)
            .style(|_| container::Style {
                background: Some(self.tokens.ui.border_strong.to_iced().into()),
                ..Default::default()
            });
        let row_content = column![
            rule,
            container(header).clip(true).height(header_height - divider),
            handle
        ]
        .width(Fill)
        .height(Length::Fixed(row_height));
        let menu_id = t.id.clone();
        menu::right_click_area(layout.track_top(track_index), row_content, move |point| {
            Message::Menu(point, None, Some(menu_id.clone()), 0)
        })
    }

    fn track_height_handle<'a>(
        &'a self,
        track: &kerframe_core::Track,
        handle_height: f32,
    ) -> Element<'a, Message> {
        canvas(HeightHandleProgram {
            track_id: track.id.clone(),
            height: self.track_height(&track.id),
            tokens: self.tokens.clone(),
        })
        .width(Fill)
        .height(Length::Fixed(handle_height))
        .into()
    }

    fn track_header_palette(
        &self,
        track: &kerframe_core::Track,
        palette: &[(C, HexColor); 8],
    ) -> (HexColor, Option<C>) {
        let index = palette
            .iter()
            .position(|(color, _)| Some(color) == track.color.as_ref());
        let marker = index.map_or(self.tokens.ui.text_muted, |i| palette[i].1);
        let next = palette.get(index.map_or(0, |i| i + 1)).map(|(c, _)| *c);
        (marker, next)
    }

    fn track_name_editor<'a>(
        &'a self,
        track: &'a kerframe_core::Track,
        name: &str,
        s: f32,
    ) -> Element<'a, Message> {
        let track_id = track.id.clone();
        let track_name = name.to_owned();
        let submit_track_id = track.id.clone();
        text_input("Track", name)
            .id(track_name_input_id(&track.id))
            .size(style::FONT_CONTROL * s)
            .padding([2. * s, 4. * s])
            .on_input(move |v| Message::Rename(track_id.clone(), v))
            .on_submit(Message::Property(Box::new(P::TrackName {
                track_id: submit_track_id,
                name: track_name,
            })))
            .style(|_, status| {
                let focused = matches!(status, text_input::Status::Focused { .. });
                let mut appearance = style::input_text(&self.tokens, focused);
                if matches!(status, text_input::Status::Active) {
                    appearance.background = self.tokens.ui.bg_panel.to_iced().into();
                    appearance.border = iced::Border::default();
                }
                appearance
            })
            .into()
    }

    fn track_id_button<'a>(
        &'a self,
        track: &'a kerframe_core::Track,
        label: String,
        marker: HexColor,
        next: Option<C>,
        s: f32,
    ) -> Element<'a, Message> {
        button(
            container(
                text(label)
                    .color(marker.to_iced())
                    .size(style::FONT_CONTROL * s)
                    .font(fonts::GEIST_MONO),
            )
            .height(Fill)
            .align_y(Alignment::Center),
        )
        .height(Length::Fixed(style::COMPACT_HEIGHT * s))
        .padding([0., 4. * s])
        .style(|_, st| button_ghost(&self.tokens, st))
        .on_press(Message::Property(Box::new(P::TrackColor {
            track_id: track.id.clone(),
            color: next,
        })))
        .into()
    }

    fn track_audio_controls<'a>(
        &'a self,
        track: &'a kerframe_core::Track,
        compact: bool,
        s: f32,
    ) -> (Vec<Element<'a, Message>>, Option<Element<'a, Message>>) {
        let mut buttons = Vec::new();
        if track.kind != K::Audio {
            return (buttons, None);
        }
        buttons.push(self.compact_button(
            "M",
            track.mute,
            Message::Property(Box::new(P::TrackMute {
                track_id: track.id.clone(),
                mute: !track.mute,
            })),
        ));
        buttons.push(self.compact_button(
            "S",
            track.solo,
            Message::Property(Box::new(P::TrackSolo {
                track_id: track.id.clone(),
                solo: !track.solo,
            })),
        ));
        if compact {
            return (buttons, None);
        }
        let transport = Arc::clone(&self.transport);
        let transport_cancel = Arc::clone(&self.transport);
        let gain = Some(
            canvas(GainSliderProgram {
                track_id: track.id.clone(),
                value: track.gain_db,
                tokens: self.tokens.clone(),
                controller: Arc::clone(&self.preview_controller),
                identity: self.snapshot.identity(),
                revision: self.snapshot.revision(),
                on_preview: Arc::new(move |track_id, gain_db| {
                    transport.preview_track_gain(track_id, gain_db);
                }),
                on_cancel: Arc::new(move |track_id| {
                    let _ = track_id;
                    transport_cancel.clear_track_gain_preview();
                }),
            })
            .width(Length::Fixed(GAIN_SLIDER_WIDTH * s))
            .height(Length::Fixed(GAIN_SLIDER_HEIGHT * s))
            .into(),
        );
        (buttons, gain)
    }

    fn track_header_cell<'a>(&'a self, parts: TrackHeaderParts<'a>) -> Element<'a, Message> {
        let TrackHeaderParts {
            track,
            color_marker,
            id_button,
            input,
            fx,
            lock,
            audio_buttons,
            gain,
            compact,
            header_height,
            s,
        } = parts;
        if compact {
            let mut compact_row = row![color_marker, id_button, container(input).width(Fill)];
            if track.kind != K::Audio {
                compact_row = compact_row.push(fx);
            }
            compact_row = compact_row.push(lock);
            if track.kind == K::Audio {
                for button in audio_buttons {
                    compact_row = compact_row.push(button);
                }
            } else {
                compact_row = compact_row.push(self.compact_button(
                    "H",
                    track.hidden,
                    Message::Property(Box::new(P::TrackHidden {
                        track_id: track.id.clone(),
                        hidden: !track.hidden,
                    })),
                ));
            }
            return container(
                compact_row
                    .align_y(Alignment::Center)
                    .spacing(2. * s)
                    .width(Fill),
            )
            .padding([0., 4. * s])
            .width(Fill)
            .height(Length::Fixed(header_height))
            .center_y(Length::Fixed(header_height))
            .into();
        }
        let title = row![color_marker, id_button, container(input).width(Fill), fx,]
            .align_y(Alignment::Center)
            .spacing(3. * s)
            .width(Fill);
        let mut buttons = row![lock].align_y(Alignment::Center).spacing(3. * s);
        for button in audio_buttons {
            buttons = buttons.push(button);
        }
        if let Some(gain) = gain {
            buttons = buttons.push(gain);
        }
        if track.kind != K::Audio {
            buttons = buttons.push(self.compact_button(
                "H",
                track.hidden,
                Message::Property(Box::new(P::TrackHidden {
                    track_id: track.id.clone(),
                    hidden: !track.hidden,
                })),
            ));
        }
        container(column![title, buttons].spacing(4. * s))
            .padding(iced::Padding {
                top: 6. * s,
                right: 5. * s,
                bottom: 0.,
                left: 5. * s,
            })
            .width(Fill)
            .height(Length::Fixed(header_height))
            .align_y(Alignment::Start)
            .into()
    }
}

struct TrackHeaderParts<'a> {
    track: &'a kerframe_core::Track,
    color_marker: Element<'a, Message>,
    id_button: Element<'a, Message>,
    input: Element<'a, Message>,
    fx: Element<'a, Message>,
    lock: Element<'a, Message>,
    audio_buttons: Vec<Element<'a, Message>>,
    gain: Option<Element<'a, Message>>,
    compact: bool,
    header_height: f32,
    s: f32,
}

#[cfg(test)]
mod header_tests;
