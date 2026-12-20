use super::*;
use crate::style;
use iced::advanced::layout::{self, Layout};
use iced::advanced::widget::{Tree, Widget, tree};
use iced::advanced::{Clipboard, Shell, overlay};
use iced::widget::{column, mouse_area, opaque, pin, responsive, stack};
use iced::{Point, Rectangle, Size, Vector, mouse};
use kerframe_core::PropertyChange as P;

/// Wraps a widget and emits a context-menu message with the pointer position on right click,
/// while delegating every other interaction (including cursor shape) to the wrapped content.
struct RightClickArea<'a> {
    track_top: f32,
    content: Element<'a, Message>,
    on_right_press: Option<Box<dyn Fn(Point) -> Message + 'a>>,
}

impl<'a> RightClickArea<'a> {
    fn new(
        track_top: f32,
        content: impl Into<Element<'a, Message>>,
        on_right_press: impl Fn(Point) -> Message + 'a,
    ) -> Self {
        Self {
            track_top,
            content: content.into(),
            on_right_press: Some(Box::new(on_right_press)),
        }
    }
}

#[derive(Default)]
struct RightClickState;

impl<'a> Widget<Message, Theme, iced::Renderer> for RightClickArea<'a> {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<RightClickState>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(RightClickState)
    }

    fn children(&self) -> Vec<Tree> {
        vec![Tree::new(&self.content)]
    }

    fn diff(&self, tree: &mut Tree) {
        tree.diff_children(std::slice::from_ref(&self.content));
    }

    fn size(&self) -> Size<Length> {
        self.content.as_widget().size()
    }

    fn layout(
        &mut self,
        tree: &mut Tree,
        renderer: &iced::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        self.content
            .as_widget_mut()
            .layout(&mut tree.children[0], renderer, limits)
    }

    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        renderer: &iced::Renderer,
        operation: &mut dyn iced::advanced::widget::Operation,
    ) {
        self.content
            .as_widget_mut()
            .operate(&mut tree.children[0], layout, renderer, operation);
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &iced::Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &iced::Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        viewport: &Rectangle,
    ) {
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
        if shell.is_event_captured() {
            return;
        }
        if matches!(
            event,
            iced::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Right))
        ) && cursor.is_over(layout.bounds())
            && let Some(position) = cursor.position()
        {
            if !viewport.contains(position) {
                return;
            }
            let origin = layout.bounds().y - self.track_top;
            let scroll_y = (viewport.y - origin).max(0.);
            let Some(handler) = &self.on_right_press else {
                return;
            };
            shell.publish(handler(position - Vector::new(0., scroll_y)));
            shell.capture_event();
        }
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &iced::Renderer,
    ) -> mouse::Interaction {
        let interaction = self.content.as_widget().mouse_interaction(
            &tree.children[0],
            layout,
            cursor,
            viewport,
            renderer,
        );
        if interaction == mouse::Interaction::Pointer {
            mouse::Interaction::None
        } else {
            interaction
        }
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut iced::Renderer,
        theme: &Theme,
        style: &iced::advanced::renderer::Style,
        layout: Layout<'_>,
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
        tree: &'b mut Tree,
        layout: Layout<'b>,
        renderer: &iced::Renderer,
        viewport: &Rectangle,
        translation: Vector,
    ) -> Option<overlay::Element<'b, Message, Theme, iced::Renderer>> {
        self.content.as_widget_mut().overlay(
            &mut tree.children[0],
            layout,
            renderer,
            viewport,
            translation,
        )
    }
}

pub(super) fn right_click_area<'a>(
    track_top: f32,
    content: impl Into<Element<'a, Message>>,
    on_right_press: impl Fn(Point) -> Message + 'a,
) -> Element<'a, Message> {
    Element::new(RightClickArea::new(track_top, content, on_right_press))
}

pub(super) fn arrows(content: Element<'_, Message>) -> Element<'_, Message> {
    Element::new(RightClickArea {
        track_top: 0.,
        content,
        on_right_press: None,
    })
}

const MENU_CONTAINER_PAD_X: f32 = 8.0;
const MENU_ITEM_PAD_X: f32 = 16.0;
const MENU_CHECK_GUTTER: f32 = 16.0;
const MENU_SHORTCUT_GAP: f32 = 24.0;
const MENU_MIN_WIDTH: f32 = 152.0;
const MENU_MAX_WIDTH: f32 = 260.0;

/// Computes the compact width of one dropdown/context menu from its actual labels,
/// shortcut hints and checkmark gutter instead of using one fixed wide constant.
pub(super) struct MenuWidth {
    scale: f32,
    max_label: f32,
    max_hint: f32,
    has_shortcuts: bool,
    has_checkable: bool,
}

impl MenuWidth {
    pub(super) fn new(scale: f32) -> Self {
        Self {
            scale: if scale.is_finite() && scale > 0.0 {
                scale
            } else {
                1.0
            },
            max_label: 0.0,
            max_hint: 0.0,
            has_shortcuts: false,
            has_checkable: false,
        }
    }

    pub(super) fn add(&mut self, label: &str, hint: Option<&str>, checkable: bool) {
        let label_width =
            elided::measure_text(label, style::FONT_CONTROL * self.scale, fonts::GEIST);
        self.max_label = self.max_label.max(label_width);
        if let Some(hint) = hint.filter(|hint| !hint.is_empty()) {
            let hint_width =
                elided::measure_text(hint, style::FONT_HUD * self.scale, fonts::GEIST_MONO);
            self.max_hint = self.max_hint.max(hint_width);
            self.has_shortcuts = true;
        }
        self.has_checkable |= checkable;
    }

    pub(super) fn width(&self) -> f32 {
        let mut width = (MENU_CONTAINER_PAD_X + MENU_ITEM_PAD_X) * self.scale + self.max_label;
        if self.has_checkable {
            width += MENU_CHECK_GUTTER * self.scale;
        }
        if self.has_shortcuts {
            width += MENU_SHORTCUT_GAP * self.scale + self.max_hint;
        }
        width.clamp(MENU_MIN_WIDTH * self.scale, MENU_MAX_WIDTH * self.scale)
    }
}

impl App {
    pub(super) fn menu_style(&self) -> container::Style {
        container::Style {
            background: Some(self.tokens.ui.context_menu_bg.to_iced().into()),
            shadow: iced::Shadow {
                color: self.tokens.ui.bg_base.to_iced().scale_alpha(0.5),
                offset: Vector::new(0., 6.),
                blur_radius: 16.,
            },
            ..style::modal_card(&self.tokens)
        }
    }
    pub(super) fn menu_entry(&self, label: &'static str, msg: Message) -> Element<'_, Message> {
        self.menu_entry_owned(label.to_owned(), msg)
    }
    pub(super) fn menu_entry_owned(&self, label: String, msg: Message) -> Element<'_, Message> {
        self.menu_entry_stated(label, msg, None, None)
    }

    pub(super) fn menu_hint(label: &str, hint_override: Option<&str>) -> String {
        if let Some(hint) = hint_override {
            return hint.to_owned();
        }
        let key = match label {
            "New Project" => "N",
            "Open…" => "O",
            "Save" => "S",
            "Save As…" => "⇧S",
            "Undo" => "Z",
            "Redo" => "⇧Z",
            "Copy" => "C",
            "Cut" => "X",
            "Paste" => "V",
            _ => "",
        };
        if key.is_empty() {
            match label {
                "Set In" => "I",
                "Set Out" => "O",
                "Enable / Disable" => "D",
                "Delete" => "Del",
                _ => "",
            }
            .to_owned()
        } else if cfg!(target_os = "macos") {
            format!("⌘{key}")
        } else {
            format!("Ctrl+{}", key.replace('⇧', "Shift+"))
        }
    }

    /// Builds one menu item. `checked` reserves a shared 16 px leading gutter for toggle
    /// checkmarks; `hint_override` replaces the inferred shortcut label.
    pub(super) fn menu_entry_stated(
        &self,
        label: String,
        msg: Message,
        checked: Option<bool>,
        hint_override: Option<String>,
    ) -> Element<'_, Message> {
        self.menu_entry_stated_highlighted(label, msg, checked, hint_override, false)
    }

    pub(super) fn menu_entry_stated_highlighted(
        &self,
        label: String,
        msg: Message,
        checked: Option<bool>,
        hint_override: Option<String>,
        highlighted: bool,
    ) -> Element<'_, Message> {
        let s = self.tokens.ui_scale;
        let hint = Self::menu_hint(&label, hint_override.as_deref());
        let enabled = match label.as_str() {
            "Paste" => !self.clipboard.clips.is_empty(),
            "Paste Attributes" => {
                self.attributes_clipboard.is_some() && !self.selected_clips.is_empty()
            }
            "Copy" | "Cut" | "Copy Attributes" => !self.selected_clips.is_empty(),
            "Undo" => self.can_undo(),
            "Redo" => self.engine.redo_depth() > 0,
            _ => true,
        };
        let destructive = matches!(label.as_str(), "Delete" | "Remove Bin" | "Remove Track")
            || label.starts_with("Ripple Delete");
        let mut title = text(label)
            .size(style::FONT_CONTROL * s)
            .wrapping(text::Wrapping::None);
        if destructive {
            title = title.color(self.tokens.ui.danger.to_iced());
        }
        let mut content = row![].align_y(Alignment::Center).spacing(4. * s);
        if let Some(checked) = checked {
            let marker = if checked { "✓" } else { "" };
            content = content.push(
                container(
                    text(marker)
                        .size(11. * s)
                        .font(fonts::GEIST_MONO)
                        .wrapping(text::Wrapping::None)
                        .color(if checked {
                            self.tokens.ui.text_primary.to_iced()
                        } else {
                            iced::Color::TRANSPARENT
                        }),
                )
                .width(Length::Fixed(16. * s))
                .height(Fill)
                .align_x(Alignment::Center)
                .align_y(Alignment::Center),
            );
        }
        content = content.push(title).push(space::horizontal()).push(
            text(hint)
                .font(fonts::GEIST_MONO)
                .size(11. * s)
                .wrapping(text::Wrapping::None)
                .color(self.tokens.ui.text_muted.to_iced()),
        );
        let tokens = self.tokens.clone();
        button(
            container(content.width(Fill))
                .height(Fill)
                .align_y(Alignment::Center),
        )
        .width(Fill)
        .height(Length::Fixed(style::CONTROL_HEIGHT * s))
        .padding([0., 8. * s])
        .on_press_maybe(enabled.then_some(msg))
        .style(move |_, st| {
            if highlighted {
                button_ghost(&tokens, button::Status::Hovered)
            } else {
                button_ghost(&tokens, st)
            }
        })
        .into()
    }
    pub(super) fn menu_rule(&self) -> Element<'_, Message> {
        container(
            container(space())
                .width(Fill)
                .height(self.tokens.metrics.border_width)
                .style(|_| container::Style {
                    background: Some(self.tokens.ui.border_subtle.to_iced().into()),
                    ..Default::default()
                }),
        )
        .padding([4. * self.tokens.ui_scale, 0.])
        .into()
    }

    pub(super) fn overlay<'a>(&'a self, base: Element<'a, Message>) -> Element<'a, Message> {
        if self.menu.is_none() && self.gap_menu.is_none() && self.export.is_none() {
            // Keep the same root widget so opening or closing a menu never resets
            // the scrollable tree below it.
            return stack![base].width(Fill).height(Fill).into();
        }
        if let Some(config) = &self.export {
            let s = self.tokens.ui_scale;
            let body = text(config.range.map_or_else(
                || "Whole Timeline".to_owned(),
                |(a, b)| {
                    format!(
                        "{} – {}",
                        crate::timeline::format_timecode_us(a),
                        crate::timeline::format_timecode_us(b)
                    )
                },
            ))
            .size(style::FONT_CONTROL * s);
            let close = Message::Action(Action::Close);
            let footer = row![
                self.control_button(
                    "Whole Timeline",
                    false,
                    true,
                    Message::Action(Action::Whole)
                ),
                self.control_button("Close", false, true, close.clone())
            ]
            .spacing(8. * s);
            return stack![
                base,
                self.modal_shell("Export range", body.into(), footer.into(), close)
            ]
            .width(Fill)
            .height(Fill)
            .into();
        }
        let close = Message::Action(Action::Close);
        let backdrop = opaque(
            mouse_area(space().width(Fill).height(Fill))
                .on_press(close.clone())
                .on_right_press(close),
        );
        let layer = responsive(move |size| {
            let s = self.tokens.ui_scale;
            let mut choices = column![];
            let mut items = Vec::new();
            let mut widths = MenuWidth::new(s);
            let mut pos = Point::new(size.width * 0.4, size.height * 0.4);
            let mut extra_height = 0.0;
            if let Some((point, clip, track, time)) = &self.menu {
                pos = *point;
                let prop = |p| Message::Property(Box::new(p));
                if let Some(id) = clip {
                    items.extend([
                        (
                            "Split",
                            Message::SplitClip {
                                clip_id: id.clone(),
                                at_us: *time,
                            },
                        ),
                        ("Cut", Message::Action(Action::Cut)),
                        ("Copy", Message::Action(Action::Copy)),
                        ("Paste", Message::Action(Action::Paste)),
                        ("Copy Attributes", Message::Action(Action::CopyAttributes)),
                        ("Paste Attributes", Message::Action(Action::PasteAttributes)),
                        ("Enable / Disable", Message::Action(Action::Toggle)),
                        ("Delete", Message::Action(Action::Delete)),
                    ]);
                } else if let Some(track_id) = track
                    && let Some((_, t)) = self.snapshot.project().find_track(track_id)
                {
                    items.push((
                        if t.locked { "Unlock" } else { "Lock" },
                        prop(P::TrackLocked {
                            track_id: t.id.clone(),
                            locked: !t.locked,
                        }),
                    ));
                    if t.kind == TrackKind::Audio {
                        items.extend([
                            (
                                if t.mute { "Unmute" } else { "Mute" },
                                prop(P::TrackMute {
                                    track_id: t.id.clone(),
                                    mute: !t.mute,
                                }),
                            ),
                            (
                                if t.solo { "Unsolo" } else { "Solo" },
                                prop(P::TrackSolo {
                                    track_id: t.id.clone(),
                                    solo: !t.solo,
                                }),
                            ),
                        ]);
                    } else {
                        items.push((
                            if t.hidden { "Show" } else { "Hide" },
                            prop(P::TrackHidden {
                                track_id: t.id.clone(),
                                hidden: !t.hidden,
                            }),
                        ));
                    }
                    items.push(("Rename Track", Message::BeginRename(t.id.clone())));
                    items.push(("Add Track", Message::AddTrack(t.kind)));
                    items.push((
                        "Remove Track",
                        Message::Edit(
                            self.snapshot.identity(),
                            self.snapshot.revision(),
                            Box::new(EditCommand::RemoveTrack {
                                track_id: t.id.clone(),
                            }),
                        ),
                    ));
                } else {
                    items.extend([
                        ("Paste", Message::Action(Action::Paste)),
                        ("Set In", Message::Action(Action::In)),
                        ("Set Out", Message::Action(Action::Out)),
                        ("Clear Work Area", Message::Action(Action::Clear)),
                        ("+ Video", Message::AddTrack(TrackKind::Video)),
                        ("+ Audio", Message::AddTrack(TrackKind::Audio)),
                        ("+ Text Track", Message::AddTrack(TrackKind::OverlayText)),
                    ]);
                }
            } else if let Some((point, track, time)) = &self.gap_menu {
                pos = *point;
                let gap_track = track.as_ref().and_then(|track_id| {
                    let (_, track) = self.snapshot.project().find_track(track_id)?;
                    if track.locked {
                        return None;
                    }
                    let next_index = track
                        .clips
                        .partition_point(|clip| clip.timeline_start < *time);
                    if next_index
                        .checked_sub(1)
                        .and_then(|index| track.clips.get(index))
                        .is_some_and(|previous| previous.timeline_end() > *time)
                    {
                        return None;
                    }
                    let next = track.clips.get(next_index)?;
                    let gap_start = if next_index > 0 {
                        track.clips[next_index - 1].timeline_end().max(0)
                    } else {
                        0
                    };
                    let gap_end = next.timeline_start;
                    (gap_start <= *time && *time < gap_end && gap_end > gap_start)
                        .then(|| track_id.clone())
                });
                if let Some(track_id) = gap_track {
                    for (label, ripple_scope) in [
                        (
                            "Ripple Delete Gap",
                            kerframe_core::RippleScope::AllUnlockedTracks,
                        ),
                        (
                            "Ripple Delete Gap (Track Only)",
                            kerframe_core::RippleScope::TrackOnly,
                        ),
                    ] {
                        items.push((
                            label,
                            Message::Edit(
                                self.snapshot.identity(),
                                self.snapshot.revision(),
                                Box::new(EditCommand::RippleDeleteGap {
                                    track_id: track_id.clone(),
                                    start_us: *time,
                                    ripple_scope,
                                }),
                            ),
                        ));
                    }
                }
                items.extend([
                    ("Paste", Message::Action(Action::Paste)),
                    ("Set In", Message::Action(Action::In)),
                    ("Set Out", Message::Action(Action::Out)),
                    ("Clear Work Area", Message::Action(Action::Clear)),
                    ("+ Video", Message::AddTrack(TrackKind::Video)),
                    ("+ Audio", Message::AddTrack(TrackKind::Audio)),
                    ("+ Text Track", Message::AddTrack(TrackKind::OverlayText)),
                ]);
            }
            let mut item_count = 0usize;
            for (label, msg) in items {
                item_count += 1;
                if item_count > 1
                    && matches!(
                        label,
                        "Cut"
                            | "Copy Attributes"
                            | "Enable / Disable"
                            | "Delete"
                            | "Set In"
                            | "+ Video"
                    )
                {
                    choices = choices.push(self.menu_rule());
                    extra_height += 9. * s;
                }
                let hint = Self::menu_hint(label, None);
                widths.add(label, Some(&hint), false);
                choices = choices.push(self.menu_entry(label, msg));
            }
            let panel_width = widths.width().min((size.width - 12. * s).max(0.));
            let panel_height =
                extra_height + item_count as f32 * style::CONTROL_HEIGHT * s + 8. * s;
            let panel = container(choices)
                .width(panel_width)
                .padding(4. * s)
                .clip(true)
                .style(|_| self.menu_style());
            pin(opaque(panel))
                .x(pos
                    .x
                    .min((size.width - panel_width - 6. * s).max(0.))
                    .max(6. * s))
                .y(pos
                    .y
                    .min((size.height - panel_height - 6. * s).max(0.))
                    .max(6. * s))
                .into()
        });
        stack![base, backdrop, layer]
            .width(Fill)
            .height(Fill)
            .into()
    }
}
