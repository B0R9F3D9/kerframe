//! Shell panels, splitters, context menus, Welcome and project modal dialogs.

use super::*;
use crate::style;
use iced::advanced::layout::{self, Layout};
use iced::advanced::widget::{Tree, Widget, tree};
use iced::advanced::{Clipboard, Shell};
use iced::widget::{column, mouse_area, opaque, pin, responsive, stack, text_input};
use iced::{Background, Border, Point, Rectangle, Shadow, Size, mouse};

fn media_asset_name(asset: &kerframe_core::Asset) -> String {
    std::path::Path::new(&asset.relative_path)
        .file_name()
        .or_else(|| std::path::Path::new(&asset.fallback_absolute_path).file_name())
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| asset.id.to_string())
}

pub(super) const FPS: [(&str, u32, u32); 8] = [
    ("23.976", 24000, 1001),
    ("24", 24, 1),
    ("25", 25, 1),
    ("29.97", 30000, 1001),
    ("30", 30, 1),
    ("50", 50, 1),
    ("59.94", 60000, 1001),
    ("60", 60, 1),
];
pub(super) const SPLITTER_THICKNESS: f32 = 6.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SplitterOrientation {
    Vertical,
    Horizontal,
}

#[derive(Clone, Copy, Debug)]
struct DragState {
    start_pointer: f32,
    start_size: f32,
    last_size: f32,
}

#[derive(Clone, Copy, Debug, Default)]
struct SplitterState {
    drag: Option<DragState>,
}

struct SplitterWidget<'a> {
    kind: SplitterKind,
    orientation: SplitterOrientation,
    current_size: f32,
    min_size: f32,
    max_size: f32,
    scale: f32,
    line_color: iced::Color,
    active_color: iced::Color,
    background: iced::Color,
    on_commit: Box<dyn Fn(f32) -> Message + 'a>,
}

impl<'a> SplitterWidget<'a> {
    fn pointer_axis(&self, point: Point) -> f32 {
        match self.orientation {
            SplitterOrientation::Vertical => point.x,
            SplitterOrientation::Horizontal => point.y,
        }
    }

    fn size_for_delta(&self, drag: &DragState, pointer: f32) -> f32 {
        let delta = match (self.kind, self.orientation) {
            (SplitterKind::LeftWidth, _) => pointer - drag.start_pointer,
            (SplitterKind::InspectorWidth, _) => drag.start_pointer - pointer,
            (SplitterKind::TimelineHeight, _) => drag.start_pointer - pointer,
        };
        (drag.start_size + delta / self.scale)
            .clamp(self.min_size, self.max_size.max(self.min_size))
    }
}

impl<'a> Widget<Message, Theme, iced::Renderer> for SplitterWidget<'a> {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<SplitterState>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(SplitterState::default())
    }

    fn children(&self) -> Vec<Tree> {
        Vec::new()
    }

    fn diff(&self, _tree: &mut Tree) {}

    fn size(&self) -> Size<Length> {
        let thickness = SPLITTER_THICKNESS * self.scale;
        match self.orientation {
            SplitterOrientation::Vertical => Size::new(Length::Fixed(thickness), Fill),
            SplitterOrientation::Horizontal => Size::new(Fill, Length::Fixed(thickness)),
        }
    }

    fn layout(
        &mut self,
        _tree: &mut Tree,
        _renderer: &iced::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        let thickness = SPLITTER_THICKNESS * self.scale;
        let size = match self.orientation {
            SplitterOrientation::Vertical => limits.resolve(
                Length::Fixed(thickness),
                Fill,
                Size::new(thickness, limits.max().height),
            ),
            SplitterOrientation::Horizontal => limits.resolve(
                Fill,
                Length::Fixed(thickness),
                Size::new(limits.max().width, thickness),
            ),
        };
        layout::Node::new(size)
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &iced::Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _renderer: &iced::Renderer,
        _clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        viewport: &Rectangle,
    ) {
        let bounds = layout.bounds();
        let state = tree.state.downcast_mut::<SplitterState>();
        match event {
            iced::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
                // Only start a drag when the press lands inside this splitter and its viewport.
                let Some(position) = cursor.position() else {
                    return;
                };
                if !bounds.contains(position) || !viewport.contains(position) {
                    return;
                }
                let axis = self.pointer_axis(position);
                let size = self.current_size.max(self.min_size);
                state.drag = Some(DragState {
                    start_pointer: axis,
                    start_size: size,
                    last_size: size,
                });
                shell.request_redraw();
                shell.capture_event();
            }
            iced::Event::Mouse(mouse::Event::CursorMoved { .. }) => {
                let Some(drag) = state.drag.as_mut() else {
                    return;
                };
                // `Cursor::Unavailable` means the pointer left the window; keep the last
                // valid clamped size until release.
                if let Some(position) = cursor.position() {
                    drag.last_size = self.size_for_delta(drag, self.pointer_axis(position));
                }
                shell.request_redraw();
                shell.capture_event();
            }
            iced::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) => {
                let Some(drag) = state.drag.take() else {
                    return;
                };
                // Release outside the window is still a valid end of the drag; use the last
                // clamped size when no pointer position is available.
                let final_size = match (cursor.position(), cursor.is_over(bounds)) {
                    (Some(position), true) => {
                        self.size_for_delta(&drag, self.pointer_axis(position))
                    }
                    (Some(position), false) => {
                        self.size_for_delta(&drag, self.pointer_axis(position))
                    }
                    (None, _) => drag.last_size,
                };
                let final_size = final_size.clamp(self.min_size, self.max_size.max(self.min_size));
                shell.publish((self.on_commit)(final_size));
                shell.request_redraw();
                shell.capture_event();
            }
            iced::Event::Window(iced::window::Event::Unfocused) if state.drag.is_some() => {
                let drag = state.drag.take().unwrap_or(DragState {
                    start_pointer: 0.0,
                    start_size: self.current_size,
                    last_size: self.current_size,
                });
                shell.publish((self.on_commit)(
                    drag.last_size
                        .clamp(self.min_size, self.max_size.max(self.min_size)),
                ));
                shell.request_redraw();
            }
            _ => {}
        }
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _viewport: &Rectangle,
        _renderer: &iced::Renderer,
    ) -> mouse::Interaction {
        let state = tree.state.downcast_ref::<SplitterState>();
        if state.drag.is_some() || cursor.is_over(layout.bounds()) {
            match self.orientation {
                SplitterOrientation::Vertical => mouse::Interaction::ResizingHorizontally,
                SplitterOrientation::Horizontal => mouse::Interaction::ResizingVertically,
            }
        } else {
            mouse::Interaction::None
        }
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut iced::Renderer,
        _theme: &Theme,
        _style: &iced::advanced::renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _viewport: &Rectangle,
    ) {
        use iced::advanced::Renderer;
        let bounds = layout.bounds();
        let state = tree.state.downcast_ref::<SplitterState>();
        let active = state.drag.is_some() || cursor.is_over(bounds);
        renderer.fill_quad(
            iced::advanced::renderer::Quad {
                bounds,
                border: Border::default(),
                shadow: Shadow::default(),
                snap: true,
            },
            Background::Color(self.background),
        );
        let line_width = if active { 2.0 } else { 1.0 };
        let line = match self.orientation {
            SplitterOrientation::Vertical => Rectangle {
                x: bounds.x + (bounds.width - line_width) / 2.0,
                y: bounds.y,
                width: line_width,
                height: bounds.height,
            },
            SplitterOrientation::Horizontal => Rectangle {
                x: bounds.x,
                y: bounds.y + (bounds.height - line_width) / 2.0,
                width: bounds.width,
                height: line_width,
            },
        };
        renderer.fill_quad(
            iced::advanced::renderer::Quad {
                bounds: line,
                border: Border::default(),
                shadow: Shadow::default(),
                snap: true,
            },
            Background::Color(if active {
                self.active_color
            } else {
                self.line_color
            }),
        );
    }
    fn overlay<'b>(
        &'b mut self,
        tree: &'b mut Tree,
        layout: Layout<'b>,
        _: &iced::Renderer,
        _: &Rectangle,
        translation: iced::Vector,
    ) -> Option<iced::advanced::overlay::Element<'b, Message, Theme, iced::Renderer>> {
        let drag = tree.state.downcast_ref::<SplitterState>().drag?;
        let b = layout.bounds() + translation;
        let delta = (drag.last_size - drag.start_size) * self.scale;
        let rect = match self.kind {
            SplitterKind::LeftWidth | SplitterKind::InspectorWidth => Rectangle {
                x: b.center_x() - 1.
                    + if self.kind == SplitterKind::LeftWidth {
                        delta
                    } else {
                        -delta
                    },
                width: 2.,
                ..b
            },
            SplitterKind::TimelineHeight => Rectangle {
                y: b.center_y() - 1. - delta,
                height: 2.,
                ..b
            },
        };
        Some(iced::advanced::overlay::Element::new(Box::new(Guide(
            rect,
            self.active_color,
        ))))
    }
}
pub(super) struct HistoryIcon(pub bool, pub iced::Color);
impl canvas::Program<Message> for HistoryIcon {
    type State = ();
    fn draw(
        &self,
        _: &(),
        renderer: &iced::Renderer,
        _: &Theme,
        bounds: Rectangle,
        _: mouse::Cursor,
    ) -> Vec<canvas::Geometry> {
        let mut frame = canvas::Frame::new(renderer, bounds.size());
        let s = bounds.width / 14.;
        let pt = |x: f32, y: f32| Point::new((if self.0 { 14. - x } else { x }) * s, y * s);
        let path = canvas::Path::new(|p| {
            p.move_to(pt(5., 1.));
            p.line_to(pt(1.5, 4.5));
            p.line_to(pt(5., 8.));
            p.move_to(pt(1.5, 4.5));
            p.line_to(pt(8., 4.5));
            p.bezier_curve_to(pt(14., 4.5), pt(14., 12.), pt(8., 12.));
            p.line_to(pt(4., 12.));
        });
        frame.stroke(
            &path,
            canvas::Stroke::default()
                .with_width(1.5 * s)
                .with_color(self.1),
        );
        vec![frame.into_geometry()]
    }
}
pub(super) struct DockIcon(pub PanelKind, pub iced::Color, pub f32);
impl canvas::Program<Message> for DockIcon {
    type State = ();
    fn draw(
        &self,
        _: &(),
        renderer: &iced::Renderer,
        _: &Theme,
        bounds: Rectangle,
        _: mouse::Cursor,
    ) -> Vec<canvas::Geometry> {
        let mut f = canvas::Frame::new(renderer, bounds.size());
        let s = self.2;
        let outline =
            canvas::Path::rectangle(Point::new(2. * s, 3. * s), Size::new(14. * s, 12. * s));
        f.stroke(
            &outline,
            canvas::Stroke::default().with_width(s).with_color(self.1),
        );
        let (x, y, w, h) = match self.0 {
            PanelKind::Left => (3.5, 4.5, 3., 9.),
            PanelKind::Inspector => (11.5, 4.5, 3., 9.),
            PanelKind::Timeline => (3.5, 10.5, 11., 3.),
        };
        f.fill_rectangle(Point::new(x * s, y * s), Size::new(w * s, h * s), self.1);
        vec![f.into_geometry()]
    }
}
struct Guide(Rectangle, iced::Color);
impl iced::advanced::Overlay<Message, Theme, iced::Renderer> for Guide {
    fn layout(&mut self, _: &iced::Renderer, _: Size) -> layout::Node {
        layout::Node::new(self.0.size()).move_to(self.0.position())
    }
    fn draw(
        &self,
        r: &mut iced::Renderer,
        _: &Theme,
        _: &iced::advanced::renderer::Style,
        l: Layout<'_>,
        _: mouse::Cursor,
    ) {
        use iced::advanced::Renderer;
        r.with_layer(l.bounds(), |r| {
            r.fill_quad(
                iced::advanced::renderer::Quad {
                    bounds: l.bounds(),
                    ..Default::default()
                },
                self.1,
            )
        });
    }
}
impl App {
    pub(super) fn splitter_handle<'a>(
        &'a self,
        kind: SplitterKind,
        orientation: SplitterOrientation,
        current_size: f32,
        min_size: f32,
        max_size: f32,
    ) -> Element<'a, Message> {
        Element::new(SplitterWidget {
            kind,
            orientation,
            current_size,
            min_size,
            max_size,
            scale: self.tokens.ui_scale,
            line_color: self.tokens.ui.border_subtle.to_iced(),
            active_color: self.tokens.ui.border_strong.to_iced(),
            background: self.tokens.ui.bg_panel.to_iced(),
            on_commit: Box::new(move |size| Message::SplitterCommitted(kind, size)),
        })
    }

    pub(super) fn effective_layout(&self, size: Size) -> UiLayout {
        let scale = self.tokens.ui_scale.max(0.01);
        let viewport_width = size.width / scale;
        let viewport_height = size.height / scale;
        let mut layout = self.layout.clone();
        layout.clamp_for_viewport(viewport_width, viewport_height);
        let rows: f32 = self
            .snapshot
            .project()
            .timeline
            .tracks
            .iter()
            .map(|t| self.track_height(&t.id))
            .sum();
        let full = rows + crate::timeline::RULER_HEIGHT + headers::FOOTER_HEIGHT;
        if (0.0..=style::CONTROL_HEIGHT).contains(&(full - layout.timeline_height_px)) {
            layout.timeline_height_px = full;
            layout.clamp_for_viewport(viewport_width, viewport_height);
        }
        if viewport_width < 780. {
            layout.inspector_collapsed = true;
        }
        if viewport_width < 580. {
            layout.left_collapsed = true;
        }
        layout
    }

    pub(super) fn tab<'a>(
        &'a self,
        label: &'a str,
        active: bool,
        msg: Message,
    ) -> Element<'a, Message> {
        let s = self.tokens.ui_scale;
        let ui = &self.tokens.ui;
        let label = container(
            text(label)
                .wrapping(text::Wrapping::None)
                .size(11. * s)
                .color(
                    if active {
                        ui.text_primary
                    } else {
                        ui.text_muted
                    }
                    .to_iced(),
                ),
        )
        .padding([0., 5. * s])
        .center_y(26. * s);
        let underline = container(space())
            .width(Fill)
            .height(2. * s)
            .style(move |_| container::Style {
                background: active.then(|| ui.text_primary.to_iced().into()),
                ..Default::default()
            });
        button(column![label, underline].width(Length::Shrink))
            .padding(0)
            .on_press(msg)
            .style(|_, st| button_ghost(&self.tokens, st))
            .into()
    }
    fn panel_header<'a>(
        &'a self,
        kind: PanelKind,
        tabs: Element<'a, Message>,
    ) -> Element<'a, Message> {
        let content = container(
            iced::widget::scrollable(tabs)
                .direction(iced::widget::scrollable::Direction::Horizontal(
                    iced::widget::scrollable::Scrollbar::hidden(),
                ))
                .width(Fill),
        )
        .clip(true)
        .width(Fill)
        .height(28. * self.tokens.ui_scale)
        .style(|_| container::Style {
            background: Some(self.tokens.ui.bg_surface.to_iced().into()),
            ..Default::default()
        });
        menu::right_click_area(0., content, move |point| Message::PanelMenu(point, kind))
    }
    pub(super) fn left_panel<'a>(&'a self, layout: &UiLayout) -> Element<'a, Message> {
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
                    canvas(browser::DropTarget(self, true))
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
            LeftTab::Explorer => self.explorer(),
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

    pub(super) fn inspector_panel<'a>(&'a self, layout: &UiLayout) -> Element<'a, Message> {
        let s = self.tokens.ui_scale;
        let tabs: [(&str, InspectorTab); 5] = [
            ("Video", InspectorTab::Video),
            ("Color", InspectorTab::Color),
            ("Audio", InspectorTab::Audio),
            ("Effects", InspectorTab::Effects),
            ("Info", InspectorTab::FileInfo),
        ];
        let mut tab_row = row![].spacing(2.0 * s).align_y(Alignment::Center);
        for (label, tab) in tabs {
            tab_row = tab_row.push(self.tab(
                label,
                layout.active_inspector_tab == tab,
                Message::SetInspectorTab(tab),
            ));
        }
        let header = self.panel_header(PanelKind::Inspector, tab_row.into());
        let project = self.snapshot.project();
        let c = &project.canvas;
        let info = |key: &'static str, value: String| {
            row![
                text(key)
                    .size(style::FONT_HUD * s)
                    .width(74. * s)
                    .wrapping(text::Wrapping::None)
                    .color(self.tokens.ui.text_muted.to_iced()),
                ElidedText::new(
                    value,
                    style::FONT_HUD * s,
                    fonts::GEIST_MONO,
                    self.tokens.ui.text_primary.to_iced()
                )
            ]
            .clip(true)
            .height(18. * s)
            .spacing(8. * s)
            .align_y(Alignment::Center)
        };
        let detail: Element<'a, Message> = match layout.active_inspector_tab {
            InspectorTab::FileInfo
                if self.layout.active_left_tab == LeftTab::Explorer
                    && self.browser.info.is_some() =>
            {
                self.browser.info.as_ref().map_or_else(
                    || space().into(),
                    |m| {
                        column![
                            info("Resolution", format!("{}×{}", m.width, m.height)),
                            info("Codec", m.video_codec.clone().unwrap_or_default()),
                            info("Duration", format!("{:.3} s", m.duration_us as f64 / 1e6)),
                            info(
                                "Frame rate",
                                m.fps.map(crate::format::fps).unwrap_or_default()
                            ),
                            info("VFR", m.is_vfr.to_string()),
                            info("Audio", m.audio_streams.len().to_string()),
                        ]
                        .padding(8. * s)
                        .spacing(3. * s)
                        .width(Fill)
                        .clip(true)
                        .into()
                    },
                )
            }
            InspectorTab::FileInfo
                if self.layout.active_left_tab == LeftTab::Media
                    && self
                        .asset_selection
                        .as_ref()
                        .and_then(|id| project.find_asset(id))
                        .is_some() =>
            {
                let asset = self
                    .asset_selection
                    .as_ref()
                    .and_then(|id| project.find_asset(id));
                asset.map_or_else(
                    || space().into(),
                    |asset| {
                        let m = &asset.metadata;
                        column![
                            info("Name", media_asset_name(asset)),
                            info("Kind", format!("{:?}", asset.kind)),
                            info("Resolution", format!("{}×{}", m.width, m.height)),
                            info("Codec", m.video_codec.clone().unwrap_or_default()),
                            info("Duration", format!("{:.3} s", m.duration_us as f64 / 1e6)),
                            info(
                                "Frame rate",
                                m.fps.map(crate::format::fps).unwrap_or_default()
                            ),
                            info("VFR", m.is_vfr.to_string()),
                            info("Audio", m.audio_streams.len().to_string()),
                        ]
                        .padding(8. * s)
                        .spacing(3. * s)
                        .width(Fill)
                        .clip(true)
                        .into()
                    },
                )
            }
            InspectorTab::FileInfo => column![
                info("Project", project.metadata.name.clone()),
                info("Resolution", format!("{}×{}", c.width, c.height)),
                info("Frame rate", format!("{} fps", crate::format::fps(c.fps))),
                info("Audio", crate::format::sample_rate_khz(c.sample_rate)),
                info("Assets", project.assets.len().to_string()),
                info("Tracks", project.timeline.tracks.len().to_string()),
                info("Bins", project.bins.len().to_string()),
                info(
                    "Path",
                    self.project_path
                        .as_ref()
                        .map_or_else(|| "Unsaved".into(), |p| p.display().to_string())
                )
            ]
            .padding(8. * s)
            .spacing(3. * s)
            .width(Fill)
            .clip(true)
            .into(),
            _ => {
                if let Some((track, _, clip)) = self
                    .primary_selected_clip()
                    .and_then(|id| project.find_clip(&id))
                {
                    column![
                        info("Clip", clip.id.to_string()),
                        info("Track", track.name.clone()),
                        info("Duration", format!("{:.3} s", clip.duration as f64 / 1e6))
                    ]
                    .padding(8. * s)
                    .spacing(3. * s)
                    .width(Fill)
                    .clip(true)
                    .into()
                } else {
                    container(
                        text("No clip selected")
                            .size(style::FONT_CONTROL * s)
                            .color(self.tokens.ui.text_secondary.to_iced()),
                    )
                    .padding(8. * s)
                    .center(Fill)
                    .into()
                }
            }
        };
        container(column![header, container(detail).height(Fill)].height(Fill))
            .width(Fill)
            .height(Fill)
            .clip(true)
            .style(|_| panel_container(&self.tokens))
            .into()
    }

    // ----- Overlays -----

    fn dismiss_button(&self, size: f32, msg: Message) -> Element<'_, Message> {
        let s = self.tokens.ui_scale;
        button(
            container(
                text("×")
                    .size(14. * s)
                    .wrapping(text::Wrapping::None)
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
    fn toast_link(&self, label: String, msg: Message) -> Element<'_, Message> {
        let s = self.tokens.ui_scale;
        button(
            container(
                text(label)
                    .size(style::FONT_CONTROL * s)
                    .wrapping(text::Wrapping::None)
                    .color(self.tokens.ui.accent.to_iced()),
            )
            .height(Fill)
            .align_y(Alignment::Center),
        )
        .height(Length::Fixed(style::COMPACT_HEIGHT * s))
        .padding([0., 4. * s])
        .on_press(msg)
        .style(|_, status| button_ghost(&self.tokens, status))
        .into()
    }
    pub(super) fn toast<'a>(&'a self, base: Element<'a, Message>) -> Element<'a, Message> {
        let mut layers = stack![base].width(Fill).height(Fill);
        let modal_open = self.show_welcome
            || self.project_settings.is_some()
            || self.unsaved_prompt.is_some()
            || self.export.is_some();
        if let Some(msg) = self
            .status_notice
            .as_ref()
            .filter(|_| self.toast_ticks > 0 && !modal_open)
        {
            let s = self.tokens.ui_scale;
            let is_error = self.action_error.as_ref() == Some(msg);
            let color = if is_error {
                self.tokens.ui.danger
            } else {
                self.tokens.ui.text_primary
            };
            let label = |value: String| {
                text(value)
                    .size(style::FONT_CONTROL * s)
                    .wrapping(text::Wrapping::None)
                    .color(color.to_iced())
            };
            let mut body = row![].spacing(8. * s).align_y(Alignment::Center);
            if let Some(path) = &self.toast_path {
                let file_name = path
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let split = (!file_name.is_empty())
                    .then(|| msg.strip_suffix(file_name.as_str()))
                    .flatten();
                if let Some(prefix) = split {
                    let prefix = prefix.trim_end();
                    if !prefix.is_empty() {
                        body = body.push(label(prefix.to_owned()));
                    }
                    body = body.push(self.toast_link(file_name, Message::Reveal));
                } else {
                    body = body.push(self.toast_link(msg.clone(), Message::Reveal));
                }
                body = body.push(self.toast_link("Reveal".to_owned(), Message::Reveal));
            } else {
                body = body.push(ElidedText::new(
                    msg.clone(),
                    style::FONT_CONTROL * s,
                    fonts::GEIST,
                    color.to_iced(),
                ));
            }
            body = body.push(menu::arrows(
                self.dismiss_button(style::COMPACT_HEIGHT, Message::DismissActionError),
            ));
            let card = container(body)
                .padding([6. * s, 10. * s])
                .width(Length::Shrink)
                .max_width(420. * s)
                .clip(true)
                .style(|_| self.menu_style());
            let toast = mouse_area(opaque(card))
                .on_enter(Message::ToastHover(true))
                .on_exit(Message::ToastHover(false));
            let meter_width = if self.layout.timeline_collapsed {
                0.0
            } else {
                editor_layout_metrics(
                    self.viewport_size,
                    s.max(0.01),
                    self.tokens.metrics.panel_gap,
                )
                .meter_width
            };
            let right_padding = if self.layout.timeline_collapsed {
                8. * s
            } else {
                meter_width + 10. * s
            };
            layers = layers.push(
                container(toast)
                    .align_right(Fill)
                    .align_bottom(Fill)
                    .padding(
                        iced::Padding::default()
                            .right(right_padding)
                            .bottom(30. * s),
                    ),
            );
        }
        layers.into()
    }
    pub(super) fn shell_overlays<'a>(&'a self, base: Element<'a, Message>) -> Element<'a, Message> {
        let mut result = base;
        if let Some(active) = self.active_menu {
            let s = self.tokens.ui_scale;
            let cmd_hint = |key: &str| {
                if cfg!(target_os = "macos") {
                    format!("⌘{key}")
                } else {
                    format!("Ctrl+{key}")
                }
            };
            let shift_hint = |key: &str| format!("Shift+{key}");
            let effective = self.effective_layout(self.viewport_size);
            let groups: Vec<Vec<(&'static str, Message, Option<bool>, Option<String>)>> =
                match active {
                    TopMenu::File => vec![
                        vec![
                            ("New Project", Message::NewProject, None, None),
                            ("Open…", Message::OpenProject, None, None),
                            (
                                "Open Recent",
                                Message::OpenRecentMenu,
                                None,
                                Some("›".to_owned()),
                            ),
                        ],
                        vec![
                            ("Save", Message::RequestSave, None, None),
                            ("Save As…", Message::RequestSaveAs, None, None),
                        ],
                        vec![(
                            "Project Settings…",
                            Message::OpenProjectSettings,
                            None,
                            None,
                        )],
                        vec![(
                            "Export Still Frame…",
                            Message::Action(Action::ExportStill),
                            None,
                            None,
                        )],
                    ],
                    TopMenu::Edit => vec![
                        vec![
                            ("Undo", Message::Undo, None, None),
                            ("Redo", Message::Redo, None, None),
                        ],
                        vec![
                            ("Cut", Message::Action(Action::Cut), None, None),
                            ("Copy", Message::Action(Action::Copy), None, None),
                            ("Paste", Message::Action(Action::Paste), None, None),
                        ],
                        vec![
                            (
                                "Copy Attributes",
                                Message::Action(Action::CopyAttributes),
                                None,
                                None,
                            ),
                            (
                                "Paste Attributes",
                                Message::Action(Action::PasteAttributes),
                                None,
                                None,
                            ),
                        ],
                    ],
                    TopMenu::View => vec![
                        vec![
                            (
                                "Left panel",
                                Message::TogglePanel(PanelKind::Left),
                                Some(!effective.left_collapsed),
                                Some(shift_hint("1")),
                            ),
                            (
                                "Inspector",
                                Message::TogglePanel(PanelKind::Inspector),
                                Some(!effective.inspector_collapsed),
                                Some(shift_hint("2")),
                            ),
                            (
                                "Timeline",
                                Message::TogglePanel(PanelKind::Timeline),
                                Some(!effective.timeline_collapsed),
                                Some(shift_hint("3")),
                            ),
                            ("Reset layout", Message::ResetLayout, Some(false), None),
                        ],
                        vec![
                            (
                                "Full resolution",
                                Message::SetPreviewScale(PreviewScale::Full),
                                Some(self.preview_scale == PreviewScale::Full),
                                Some(cmd_hint("1")),
                            ),
                            (
                                "Half resolution",
                                Message::SetPreviewScale(PreviewScale::Half),
                                Some(self.preview_scale == PreviewScale::Half),
                                Some(cmd_hint("2")),
                            ),
                            (
                                "Quarter resolution",
                                Message::SetPreviewScale(PreviewScale::Quarter),
                                Some(self.preview_scale == PreviewScale::Quarter),
                                Some(cmd_hint("3")),
                            ),
                            (
                                "Eighth resolution",
                                Message::SetPreviewScale(PreviewScale::Eighth),
                                Some(self.preview_scale == PreviewScale::Eighth),
                                Some(cmd_hint("4")),
                            ),
                        ],
                    ],
                };
            let mut items = column![];
            let mut widths = menu::MenuWidth::new(s);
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
                        hint,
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
                result,
                backdrop,
                pin(opaque(popup))
                    .x(active.popup_x() * s)
                    .y(top_menu::TOP_MENU_BAR_HEIGHT * s)
            ];
            if active == TopMenu::File && self.submenu_open == Some(SubmenuId::OpenRecent) {
                let metrics = self.open_recent_metrics();
                let layout = self.top_menu_layout();
                let submenu = self.open_recent_submenu(&metrics);
                layers = layers.push(pin(opaque(submenu)).x(layout.submenu.x).y(layout.submenu.y));
            }
            result = layers.width(Fill).height(Fill).into();
        } else {
            result = stack![result].width(Fill).height(Fill).into();
        }
        if self.panel_menu.is_some() {
            result = self.panel_menu_overlay(result);
        }
        if self.media_menu.is_some() {
            result = self.media_menu_overlay(result);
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
        result
    }

    pub(super) fn modal_shell<'a>(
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
        .height(Length::Fixed(
            (36. * s - self.tokens.metrics.border_width).max(0.0),
        ))
        .padding([0., 12. * s])
        .width(Fill)
        .align_y(Alignment::Center);
        let body = container(body).padding(16. * s).width(Fill).clip(true);
        let footer = container(row![space::horizontal(), footer])
            .padding([10. * s, 16. * s])
            .width(Fill)
            .align_y(Alignment::Center);
        let card = container(column![head, rule(), body, rule(), footer])
            .width(Length::Fixed(460. * s))
            .style(|_| style::modal_card(&self.tokens));
        self.modal_layer(card.into(), Some(close))
    }
    fn modal_layer<'a>(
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

    fn welcome_overlay<'a>(&'a self, base: Element<'a, Message>) -> Element<'a, Message> {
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
            self.control_button("Open…", false, true, Message::OpenProject),
            self.control_button("New Project", true, true, Message::NewProject)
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
    fn unsaved_overlay<'a>(&'a self, base: Element<'a, Message>) -> Element<'a, Message> {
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
                true,
                true,
                Message::UnsavedDecision(UnsavedDecision::Save)
            ),
            self.control_button(
                "Don't Save",
                false,
                true,
                Message::UnsavedDecision(UnsavedDecision::DontSave)
            ),
            self.control_button(
                "Cancel",
                false,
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
    fn project_settings_overlay<'a>(&'a self, base: Element<'a, Message>) -> Element<'a, Message> {
        let s = self.tokens.ui_scale;
        let Some(draft) = self.project_settings.as_ref() else {
            return base;
        };
        let field = |label: &'a str, value: &'a str, kind: ProjectSettingsField, is_mono: bool| {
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
            let _ = is_mono;
            column![
                text(label)
                    .size(style::FONT_HUD * s)
                    .color(self.tokens.ui.text_secondary.to_iced()),
                input,
            ]
            .spacing(2.0 * s)
            .width(Fill)
        };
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
                    field(
                        "Numerator",
                        &draft.fps_num,
                        ProjectSettingsField::FpsNum,
                        true
                    ),
                    field(
                        "Denominator",
                        &draft.fps_den,
                        ProjectSettingsField::FpsDen,
                        true
                    )
                ]
                .spacing(8. * s),
            );
        }
        let ratio = draft.width.parse::<u32>().unwrap_or_default() as f64
            / draft.height.parse::<u32>().unwrap_or_default() as f64;
        let body = column![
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
                .into()
            ),
            row![
                field("Width", &draft.width, ProjectSettingsField::Width, true),
                field("Height", &draft.height, ProjectSettingsField::Height, true),
            ]
            .spacing(8.0 * s),
            fps,
            field(
                "Sample rate (Hz)",
                &draft.sample_rate,
                ProjectSettingsField::SampleRate,
                true,
            ),
            text("Color space: BT.709")
                .size(style::FONT_HUD * s)
                .color(self.tokens.ui.text_secondary.to_iced()),
            row![
                text("Match First Clip:")
                    .size(style::FONT_HUD * s)
                    .color(self.tokens.ui.text_secondary.to_iced()),
                self.segment(
                    row![
                        self.segment_button(
                            "Ask",
                            self.settings.general.match_first_clip
                                == kerframe_core::MatchFirstClipPolicy::Ask,
                            Message::SetMatchFirstClipPolicy(
                                kerframe_core::MatchFirstClipPolicy::Ask
                            )
                        ),
                        self.segment_button(
                            "Always",
                            self.settings.general.match_first_clip
                                == kerframe_core::MatchFirstClipPolicy::Always,
                            Message::SetMatchFirstClipPolicy(
                                kerframe_core::MatchFirstClipPolicy::Always
                            )
                        ),
                        self.segment_button(
                            "Never",
                            self.settings.general.match_first_clip
                                == kerframe_core::MatchFirstClipPolicy::Never,
                            Message::SetMatchFirstClipPolicy(
                                kerframe_core::MatchFirstClipPolicy::Never
                            )
                        ),
                    ]
                    .spacing(s)
                    .into()
                )
            ]
            .spacing(8. * s)
            .align_y(Alignment::Center),
            if let Some(error) = self.action_error.as_ref() {
                text(error.as_str())
                    .size(style::FONT_HUD * s)
                    .color(self.tokens.ui.danger.to_iced())
            } else {
                text("")
                    .size(style::FONT_HUD * s)
                    .color(self.tokens.ui.text_muted.to_iced())
            },
        ]
        .spacing(10. * s);
        let footer = row![
            self.control_button("Cancel", false, true, Message::CancelProjectSettings),
            self.control_button("Apply", true, true, Message::ApplyProjectSettings)
        ]
        .spacing(8. * s);
        stacked(
            base,
            self.modal_shell(
                "Project Settings",
                body.into(),
                footer.into(),
                Message::CancelProjectSettings,
            ),
        )
    }
    fn open_recent_submenu<'a>(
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

    fn media_menu_overlay<'a>(&'a self, base: Element<'a, Message>) -> Element<'a, Message> {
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
            let mut widths = menu::MenuWidth::new(scale);
            for (index, group) in groups.into_iter().enumerate() {
                if index > 0 {
                    choices = choices.push(self.menu_rule());
                }
                for (label, msg) in group {
                    widths.add(&label, None, false);
                    choices = choices.push(self.menu_entry_owned(label, msg));
                }
            }
            let panel_width = widths.width().min((size.width - 12. * scale).max(0.));
            let panel_height =
                (item_count as f32 * style::CONTROL_HEIGHT + rule_count as f32 * 9.0 + 8.0) * scale;
            let panel = container(choices)
                .width(panel_width)
                .padding(4. * scale)
                .clip(true)
                .style(|_| self.menu_style());
            pin(opaque(panel))
                .x(point
                    .x
                    .min((size.width - panel_width - 6. * scale).max(6. * scale))
                    .max(6. * scale))
                .y(point
                    .y
                    .min((size.height - panel_height - 6. * scale).max(6. * scale))
                    .max(6. * scale))
                .into()
        });
        stacked(stacked(base, backdrop), layer.into())
    }

    fn panel_menu_overlay<'a>(&'a self, base: Element<'a, Message>) -> Element<'a, Message> {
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
            let mut widths = menu::MenuWidth::new(scale);
            for (index, group) in groups.into_iter().enumerate() {
                if index > 0 {
                    choices = choices.push(self.menu_rule());
                }
                for (label, msg) in group {
                    widths.add(label, None, false);
                    choices = choices.push(self.menu_entry(label, msg));
                }
            }
            let panel_width = widths.width().min((size.width - 12. * scale).max(0.));
            let panel_height =
                (item_count as f32 * style::CONTROL_HEIGHT + rule_count as f32 * 9.0 + 8.0) * scale;
            let panel = container(choices)
                .width(panel_width)
                .padding(4. * scale)
                .clip(true)
                .style(|_| self.menu_style());
            pin(opaque(panel))
                .x(point
                    .x
                    .min((size.width - panel_width - 6. * scale).max(6. * scale))
                    .max(6. * scale))
                .y(point
                    .y
                    .min((size.height - panel_height - 6. * scale).max(6. * scale))
                    .max(6. * scale))
                .into()
        });
        stacked(stacked(base, backdrop), layer.into())
    }
}

fn stacked<'a>(base: Element<'a, Message>, layer: Element<'a, Message>) -> Element<'a, Message> {
    stack![base, layer].width(Fill).height(Fill).into()
}

pub(super) fn reveal(path: &std::path::Path) -> std::io::Result<()> {
    use std::process::Command;
    #[cfg(target_os = "macos")]
    let status = Command::new("open").arg("-R").arg(path).status()?;
    #[cfg(windows)]
    let status = {
        let mut arg = std::ffi::OsString::from("/select,");
        arg.push(path.as_os_str());
        Command::new("explorer").arg(arg).status()?
    };
    #[cfg(not(any(windows, target_os = "macos")))]
    let status = {
        use std::os::unix::ffi::OsStrExt;
        let mut uri = String::from("file://");
        for &b in path.as_os_str().as_bytes() {
            if b.is_ascii_alphanumeric() || b == b'/' {
                uri.push(char::from(b));
            } else {
                use std::fmt::Write;
                let _ = write!(uri, "%{b:02X}");
            }
        }
        if Command::new("gdbus")
            .args([
                "call",
                "--session",
                "--dest",
                "org.freedesktop.FileManager1",
                "--object-path",
                "/org/freedesktop/FileManager1",
                "--method",
                "org.freedesktop.FileManager1.ShowItems",
                &format!("['{uri}']"),
                "",
            ])
            .status()
            .is_ok_and(|s| s.success())
        {
            return Ok(());
        }
        Command::new("xdg-open")
            .arg(path.parent().unwrap_or(path))
            .status()?
    };
    if status.success() {
        Ok(())
    } else {
        Err(std::io::Error::other("Could not reveal file"))
    }
}
#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use iced::advanced::layout::{self, Layout};
    use iced::advanced::widget::Tree;
    use iced::{Event, Point, Rectangle, Size, mouse};

    use super::{SplitterKind, SplitterOrientation, SplitterWidget};
    use crate::app::Message;

    fn renderer() -> iced::Renderer {
        use iced::advanced::renderer::Headless;
        pollster::block_on(iced::Renderer::new(
            iced::Font::DEFAULT,
            iced::Pixels(14.0),
            Some("tiny-skia"),
        ))
        .unwrap()
    }

    fn make_splitter(
        kind: SplitterKind,
        orientation: SplitterOrientation,
        size: f32,
        commits: Rc<RefCell<Vec<f32>>>,
    ) -> iced::Element<'static, Message> {
        iced::Element::new(SplitterWidget {
            kind,
            orientation,
            current_size: size,
            min_size: 100.0,
            max_size: 500.0,
            scale: 1.0,
            line_color: iced::Color::BLACK,
            active_color: iced::Color::WHITE,
            background: iced::Color::BLACK,
            on_commit: Box::new(move |value| {
                commits.borrow_mut().push(value);
                Message::DismissActionError
            }),
        })
    }

    fn send(
        element: &mut iced::Element<'static, Message>,
        tree: &mut Tree,
        node: &layout::Node,
        renderer: &iced::Renderer,
        event: Event,
        cursor: mouse::Cursor,
    ) -> (iced::event::Status, Vec<Message>) {
        let mut messages = Vec::new();
        let viewport = Rectangle::new(Point::ORIGIN, Size::new(600.0, 400.0));
        let mut clipboard = iced::advanced::clipboard::Null;
        let mut shell = iced::advanced::Shell::new(&mut messages);
        element.as_widget_mut().update(
            tree,
            &event,
            Layout::new(node),
            cursor,
            renderer,
            &mut clipboard,
            &mut shell,
            &viewport,
        );
        (shell.event_status(), messages)
    }

    #[test]
    fn vertical_splitter_checks_press_bounds_and_release_outside_window() {
        let commits = Rc::new(RefCell::new(Vec::new()));
        let mut element = make_splitter(
            SplitterKind::LeftWidth,
            SplitterOrientation::Vertical,
            300.0,
            Rc::clone(&commits),
        );
        let renderer = renderer();
        let mut tree = Tree::new(&element);
        let node = element.as_widget_mut().layout(
            &mut tree,
            &renderer,
            &layout::Limits::new(Size::ZERO, Size::new(5.0, 400.0)),
        );
        assert_eq!(node.bounds().width, 5.0);

        // Press outside the splitter does not start a drag or capture the event.
        let (status, messages) = send(
            &mut element,
            &mut tree,
            &node,
            &renderer,
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)),
            mouse::Cursor::Available(Point::new(40.0, 20.0)),
        );
        assert_eq!(status, iced::event::Status::Ignored);
        assert!(messages.is_empty());
        let (status, _) = send(
            &mut element,
            &mut tree,
            &node,
            &renderer,
            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
            mouse::Cursor::Available(Point::new(60.0, 20.0)),
        );
        assert_eq!(status, iced::event::Status::Ignored);
        assert!(commits.borrow().is_empty());

        // Press inside, move, then release when the cursor left the window: commits the last
        // clamped size once and does not repeat on a duplicate release.
        let (status, _) = send(
            &mut element,
            &mut tree,
            &node,
            &renderer,
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)),
            mouse::Cursor::Available(Point::new(2.0, 20.0)),
        );
        assert_eq!(status, iced::event::Status::Captured);
        let (status, _) = send(
            &mut element,
            &mut tree,
            &node,
            &renderer,
            Event::Mouse(mouse::Event::CursorMoved {
                position: Point::new(70.0, 20.0),
            }),
            mouse::Cursor::Available(Point::new(70.0, 20.0)),
        );
        assert_eq!(status, iced::event::Status::Captured);
        let (status, _) = send(
            &mut element,
            &mut tree,
            &node,
            &renderer,
            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
            mouse::Cursor::Unavailable,
        );
        assert_eq!(status, iced::event::Status::Captured);
        assert_eq!(commits.borrow().as_slice(), &[368.0]);
        let (_, _) = send(
            &mut element,
            &mut tree,
            &node,
            &renderer,
            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
            mouse::Cursor::Available(Point::new(500.0, 20.0)),
        );
        assert_eq!(commits.borrow().as_slice(), &[368.0]);

        // Release far outside the bounds clamps to the maximum.
        let _ = send(
            &mut element,
            &mut tree,
            &node,
            &renderer,
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)),
            mouse::Cursor::Available(Point::new(2.0, 20.0)),
        );
        let _ = send(
            &mut element,
            &mut tree,
            &node,
            &renderer,
            Event::Mouse(mouse::Event::CursorMoved {
                position: Point::new(900.0, 20.0),
            }),
            mouse::Cursor::Available(Point::new(900.0, 20.0)),
        );
        let _ = send(
            &mut element,
            &mut tree,
            &node,
            &renderer,
            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
            mouse::Cursor::Available(Point::new(900.0, 20.0)),
        );
        assert_eq!(commits.borrow().last().copied(), Some(500.0));
    }

    #[test]
    fn horizontal_timeline_splitter_drags_up_to_increase_height() {
        let commits = Rc::new(RefCell::new(Vec::new()));
        let mut element = make_splitter(
            SplitterKind::TimelineHeight,
            SplitterOrientation::Horizontal,
            240.0,
            Rc::clone(&commits),
        );
        let renderer = renderer();
        let mut tree = Tree::new(&element);
        let node = element.as_widget_mut().layout(
            &mut tree,
            &renderer,
            &layout::Limits::new(Size::ZERO, Size::new(600.0, 5.0)),
        );
        assert_eq!(node.bounds().height, 5.0);
        let _ = send(
            &mut element,
            &mut tree,
            &node,
            &renderer,
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)),
            mouse::Cursor::Available(Point::new(30.0, 2.0)),
        );
        let _ = send(
            &mut element,
            &mut tree,
            &node,
            &renderer,
            Event::Mouse(mouse::Event::CursorMoved {
                position: Point::new(30.0, -38.0),
            }),
            mouse::Cursor::Available(Point::new(30.0, -38.0)),
        );
        let _ = send(
            &mut element,
            &mut tree,
            &node,
            &renderer,
            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
            mouse::Cursor::Unavailable,
        );
        assert_eq!(commits.borrow().as_slice(), &[280.0]);
    }
}
