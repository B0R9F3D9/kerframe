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
    on_right_press: Box<dyn Fn(Point) -> Message + 'a>,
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
            on_right_press: Box::new(on_right_press),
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
            shell.publish((self.on_right_press)(position - Vector::new(0., scroll_y)));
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

impl App {
    pub(super) fn overlay<'a>(&'a self, base: Element<'a, Message>) -> Element<'a, Message> {
        if self.menu.is_none() && self.gap_menu.is_none() && self.export.is_none() {
            // Keep the same root widget so opening or closing a menu never resets
            // the scrollable tree below it.
            return stack![base].width(Fill).height(Fill).into();
        }
        let close = Message::Action(Action::Close);
        let backdrop = opaque(
            mouse_area(space().width(Fill).height(Fill))
                .on_press(close.clone())
                .on_right_press(close),
        );
        let layer = responsive(move |size| {
            let s = self.tokens.ui_scale;
            let mut choices = column![].spacing(2. * s);
            let mut items = Vec::new();
            let mut pos = Point::new(size.width * 0.4, size.height * 0.4);
            let mut extra_height = 0.0;
            if let Some(config) = &self.export {
                choices = choices
                    .push(text("Export range").size(style::FONT_PRIMARY * s))
                    .push(
                        text(config.range.map_or_else(
                            || "Whole Timeline".to_owned(),
                            |(a, b)| {
                                format!(
                                    "{} – {}",
                                    crate::timeline::format_timecode_us(a),
                                    crate::timeline::format_timecode_us(b)
                                )
                            },
                        ))
                        .size(style::FONT_HUD * s),
                    );
                extra_height = 42. * s;
                items.extend([
                    ("Whole Timeline", Message::Action(Action::Whole)),
                    ("Close", Message::Action(Action::Close)),
                ]);
            } else if let Some((point, clip, track, time)) = &self.menu {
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
                        ("Copy", Message::Action(Action::Copy)),
                        ("Cut", Message::Action(Action::Cut)),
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
                choices = choices.push(
                    button(style::button_label(
                        label,
                        style::FONT_CONTROL * s,
                        None,
                        false,
                    ))
                    .width(Fill)
                    .height(Length::Fixed(style::CONTROL_HEIGHT * s))
                    .padding([0., 8. * s])
                    .style(|_, st| button_ghost(&self.tokens, st))
                    .on_press(msg),
                );
            }
            let panel_width = 210. * s;
            let panel_height =
                (extra_height + item_count as f32 * (style::CONTROL_HEIGHT + 2.0) * s + 12. * s)
                    .max(40. * s);
            let panel = container(choices)
                .width(panel_width)
                .padding(6. * s)
                .style(|_| container::Style {
                    background: Some(self.tokens.ui.context_menu_bg.to_iced().into()),
                    ..crate::style::card_surface(&self.tokens)
                });
            pin(opaque(panel))
                .x(pos
                    .x
                    .min((size.width - panel_width - 4. * s).max(0.))
                    .max(0.))
                .y(pos
                    .y
                    .min((size.height - panel_height - 4. * s).max(0.))
                    .max(0.))
                .into()
        });
        stack![base, backdrop, layer]
            .width(Fill)
            .height(Fill)
            .into()
    }
}
