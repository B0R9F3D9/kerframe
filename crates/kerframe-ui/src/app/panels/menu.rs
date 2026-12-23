//! Context-menu styling and menu entry widgets.

use crate::app::Action;
use crate::app::App;
use crate::app::Message;
use crate::app::widgets::menu::MenuWidth;
use crate::fonts;
use crate::style;
use crate::style::button_ghost;
use iced::widget::column;
use iced::widget::{
    button, container, mouse_area, opaque, pin, responsive, row, space, stack, text,
};
use iced::{Alignment, Element, Fill, Length, Point, Shadow, Vector};
use kerframe_core::PropertyChange as P;
use kerframe_core::{EditCommand, TrackKind};

impl App {
    pub(crate) fn menu_style(&self) -> container::Style {
        container::Style {
            background: Some(self.tokens.ui.context_menu_bg.to_iced().into()),
            shadow: Shadow {
                color: self.tokens.ui.bg_base.to_iced().scale_alpha(0.5),
                offset: Vector::new(0., 6.),
                blur_radius: 16.,
            },
            ..style::modal_card(&self.tokens)
        }
    }
    pub(crate) fn menu_entry(&self, label: &'static str, msg: Message) -> Element<'_, Message> {
        self.menu_entry_owned(label.to_owned(), msg)
    }
    pub(crate) fn menu_entry_owned(&self, label: String, msg: Message) -> Element<'_, Message> {
        self.menu_entry_stated(label, msg, None, None)
    }

    pub(crate) fn menu_entry_stated(
        &self,
        label: String,
        msg: Message,
        checked: Option<bool>,
        hint_override: Option<&str>,
    ) -> Element<'_, Message> {
        self.menu_entry_stated_highlighted(label, msg, checked, hint_override, false)
    }

    pub(crate) fn menu_entry_stated_highlighted(
        &self,
        label: String,
        msg: Message,
        checked: Option<bool>,
        hint_override: Option<&str>,
        highlighted: bool,
    ) -> Element<'_, Message> {
        let s = self.tokens.ui_scale;
        let hint = Self::menu_hint(&label, hint_override);
        let enabled = match label.as_str() {
            "Paste" => !self.clipboard.clips.is_empty(),
            "Paste Attributes" => {
                self.attributes_clipboard.is_some() && !self.selected_clips.is_empty()
            }
            "Copy" | "Cut" | "Copy Attributes" | "Unlink" | "Ripple Delete" => {
                !self.selected_clips.is_empty()
            }
            "Link" => self.selected_clips.len() >= 2,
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
    pub(crate) fn menu_rule(&self) -> Element<'_, Message> {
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

    pub(super) fn context_menu_panel<'a>(
        &'a self,
        choices: iced::widget::Column<'a, Message>,
        preferred_width: f32,
        item_count: usize,
        rule_count: usize,
        size: iced::Size,
        pos: Point,
    ) -> Element<'a, Message> {
        let s = self.tokens.ui_scale;
        let margin = 6. * s;
        let padding = 4. * s;
        let width = preferred_width.min((size.width - 2. * margin).max(0.));
        let rule_height = 8. * s + self.tokens.metrics.border_width;
        let height = item_count as f32 * style::CONTROL_HEIGHT * s
            + rule_count as f32 * rule_height
            + 2. * padding;
        let panel = container(iced::widget::scrollable(choices).spacing(0.))
            .max_height((size.height - 2. * margin).max(0.))
            .width(width)
            .padding(padding)
            .clip(true)
            .style(|_| self.menu_style());
        pin(opaque(panel))
            .x(pos.x.min(size.width - width - margin).max(margin))
            .y(pos.y.min(size.height - height - margin).max(margin))
            .into()
    }

    pub(crate) fn overlay<'a>(&'a self, base: Element<'a, Message>) -> Element<'a, Message> {
        if self.menu.is_none()
            && self.gap_menu.is_none()
            && self.marker_menu.is_none()
            && self.export.is_none()
        {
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
            let mut marker_entries: Vec<(String, Message, Option<bool>)> = Vec::new();
            let mut widths = MenuWidth::new(s);
            let mut pos = Point::new(size.width * 0.4, size.height * 0.4);
            let mut rule_count = 0;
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
                        ("Ripple Delete", Message::Action(Action::RippleDelete)),
                        (
                            "Ripple Delete (Track Only)",
                            Message::Edit(
                                self.snapshot.identity(),
                                self.snapshot.revision(),
                                Box::new(EditCommand::RippleDelete {
                                    clip_id: id.clone(),
                                    ripple_scope: kerframe_core::RippleScope::TrackOnly,
                                }),
                            ),
                        ),
                    ]);
                    let linked = self
                        .snapshot
                        .project()
                        .find_clip(id)
                        .is_some_and(|(_, _, clip)| clip.link_group.is_some());
                    items.push(if linked {
                        ("Unlink", Message::Action(Action::Unlink))
                    } else {
                        ("Link", Message::Action(Action::Link))
                    });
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
                        ("Add Marker", Message::AddMarkerAt(*time)),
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
                    ("Add Marker", Message::AddMarkerAt(*time)),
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
            if let Some((point, marker_id)) = &self.marker_menu {
                pos = *point;
                if let Some((_, marker)) = self.snapshot.project().find_marker(marker_id) {
                    marker_entries.extend([
                        (
                            "Rename Marker…".to_owned(),
                            Message::BeginRenameMarker(marker_id.clone()),
                            Some(false),
                        ),
                        (
                            "Move to Playhead".to_owned(),
                            Message::Edit(
                                self.snapshot.identity(),
                                self.snapshot.revision(),
                                Box::new(EditCommand::MoveMarker {
                                    marker_id: marker_id.clone(),
                                    time_us: self.transport.playhead_us(),
                                }),
                            ),
                            Some(false),
                        ),
                        (
                            "Remove Marker".to_owned(),
                            Message::Edit(
                                self.snapshot.identity(),
                                self.snapshot.revision(),
                                Box::new(EditCommand::RemoveMarker {
                                    marker_id: marker_id.clone(),
                                }),
                            ),
                            Some(false),
                        ),
                    ]);
                    let colors: [(&str, Option<kerframe_core::MarkerColor>); 9] = [
                        ("Default", None),
                        ("Blue", Some(kerframe_core::MarkerColor::Blue)),
                        ("Teal", Some(kerframe_core::MarkerColor::Teal)),
                        ("Green", Some(kerframe_core::MarkerColor::Green)),
                        ("Yellow", Some(kerframe_core::MarkerColor::Yellow)),
                        ("Orange", Some(kerframe_core::MarkerColor::Orange)),
                        ("Red", Some(kerframe_core::MarkerColor::Red)),
                        ("Purple", Some(kerframe_core::MarkerColor::Purple)),
                        ("Gray", Some(kerframe_core::MarkerColor::Gray)),
                    ];
                    for (name, color) in colors {
                        let label = match name {
                            "Default" => "Color: Default".to_owned(),
                            other => format!("Color: {other}"),
                        };
                        marker_entries.push((
                            label,
                            Message::SetMarkerColor(marker_id.clone(), color),
                            Some(marker.color == color),
                        ));
                    }
                }
            }
            for (label, msg) in items {
                item_count += 1;
                if item_count > 1
                    && matches!(
                        label,
                        "Cut"
                            | "Copy Attributes"
                            | "Enable / Disable"
                            | "Delete"
                            | "Ripple Delete"
                            | "Add Marker"
                            | "Set In"
                            | "+ Video"
                    )
                {
                    choices = choices.push(self.menu_rule());
                    rule_count += 1;
                }
                let hint = Self::menu_hint(label, None);
                widths.add(label, Some(&hint), false);
                choices = choices.push(self.menu_entry(label, msg));
            }
            for (index, (label, msg, checked)) in marker_entries.into_iter().enumerate() {
                item_count += 1;
                if index == 3 || index == 4 {
                    choices = choices.push(self.menu_rule());
                    rule_count += 1;
                }
                let resolved_hint = Self::menu_hint(&label, None);
                widths.add(&label, Some(&resolved_hint), true);
                choices = choices.push(self.menu_entry_stated(label, msg, checked, None));
            }
            self.context_menu_panel(choices, widths.width(), item_count, rule_count, size, pos)
        });
        stack![base, backdrop, layer]
            .width(Fill)
            .height(Fill)
            .into()
    }
}
