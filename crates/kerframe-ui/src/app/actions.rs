use super::*;
use iced::keyboard::{Event, Key};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Action {
    Copy,
    Cut,
    Paste,
    CopyAttributes,
    PasteAttributes,
    Delete,
    Toggle,
    Forward,
    In,
    Out,
    Clear,
    Close,
    Export,
    Whole,
}

pub(super) fn shortcut(event: iced::Event) -> Option<Message> {
    use iced::keyboard::key::{Code, Named, Physical};
    let iced::Event::Keyboard(Event::KeyPressed {
        key,
        physical_key,
        modifiers,
        repeat: false,
        ..
    }) = event
    else {
        return None;
    };
    if key == Key::Named(Named::Escape) {
        return Some(Message::Action(Action::Close));
    }
    if matches!(key, Key::Named(Named::Delete | Named::Backspace)) {
        return Some(Message::Action(Action::Delete));
    }
    let Physical::Code(code) = physical_key else {
        return None;
    };
    let ctrl = modifiers.control() || modifiers.command();
    let alt = modifiers.alt();
    let shift = modifiers.shift();
    let action = match (code, ctrl, alt, shift) {
        (Code::KeyC, true, false, false) => Action::Copy,
        (Code::KeyX, true, false, false) => Action::Cut,
        (Code::KeyV, true, false, false) => Action::Paste,
        (Code::KeyX, false, true, false) => Action::Clear,
        (Code::KeyA, false, false, false) => Action::Forward,
        (Code::KeyD, false, false, false) => Action::Toggle,
        (Code::KeyI, false, false, false) => Action::In,
        (Code::KeyO, false, false, false) => Action::Out,
        (Code::KeyZ, true, false, _) => {
            return Some(if shift { Message::Redo } else { Message::Undo });
        }
        _ => return None,
    };
    Some(Message::Action(action))
}

impl App {
    pub(super) fn action(&mut self, action: Action) {
        let project = self.snapshot.project();
        let now = self.transport.playhead_us();
        let selected = || {
            project
                .timeline
                .tracks
                .iter()
                .enumerate()
                .flat_map(|(i, t)| t.clips.iter().map(move |c| (i, t.kind, c)))
                .filter(|(_, _, c)| self.selected_clips.contains(&c.id))
        };
        let mut replacement = None;
        let mut next_selection = None;
        let mut commands = Vec::new();
        let label = match action {
            Action::Close => {
                self.rename = None;
                self.rename_focus = None;
                self.export = None;
                self.menu = None;
                self.gap_menu = None;
                return;
            }
            Action::CopyAttributes => {
                self.copy_clip_attributes();
                return;
            }
            Action::PasteAttributes => {
                self.paste_clip_attributes();
                return;
            }
            Action::Export => {
                self.export = Some(kerframe_core::ExportConfig {
                    range: project.timeline.work_area,
                    ..Default::default()
                });
                return;
            }
            Action::Whole => {
                if let Some(c) = &mut self.export {
                    c.range = None;
                }
                return;
            }
            Action::Forward => {
                self.selected_clips = project
                    .timeline
                    .tracks
                    .iter()
                    .flat_map(|t| &t.clips)
                    .filter(|c| c.timeline_start >= now)
                    .map(|c| c.id.clone())
                    .collect();
                self.clear_timeline_caches();
                return;
            }
            Action::In | Action::Out | Action::Clear => {
                let (a, b) = project
                    .timeline
                    .work_area
                    .unwrap_or((0, timeline_end_us(project)));
                let range = match action {
                    Action::In => Some((
                        now,
                        b.max(now.saturating_add(project.canvas.fps.frame_to_us_round(1).max(1))),
                    )),
                    Action::Out if now > 0 => Some((if a < now { a } else { 0 }, now)),
                    Action::Out => return,
                    _ => None,
                };
                if project.timeline.work_area == range {
                    return;
                }
                commands.push(EditCommand::SetWorkArea { range });
                "Work area"
            }
            Action::Copy | Action::Cut => {
                let Some(anchor_us) = selected().map(|(_, _, c)| c.timeline_start).min() else {
                    return;
                };
                let buffer = TimelineClipboard {
                    anchor_us,
                    clips: selected().map(|(i, k, c)| (i, k, (**c).clone())).collect(),
                };
                if action == Action::Copy {
                    self.clipboard = buffer;
                    return;
                }
                commands.extend(selected().map(|(_, _, c)| EditCommand::RemoveClip {
                    clip_id: c.id.clone(),
                }));
                replacement = Some(buffer);
                "Cut"
            }
            Action::Delete => {
                commands.extend(selected().map(|(_, _, c)| EditCommand::RemoveClip {
                    clip_id: c.id.clone(),
                }));
                "Delete"
            }
            Action::Toggle => {
                commands.extend(selected().map(|(_, _, c)| EditCommand::SetProperty {
                    change: PropertyChange::ClipEnabled {
                        clip_id: c.id.clone(),
                        enabled: !c.enabled,
                    },
                }));
                "Enable / disable"
            }
            Action::Paste => {
                let mut ids = BTreeSet::new();
                let mut groups: BTreeMap<kerframe_core::LinkGroupId, kerframe_core::LinkGroupId> =
                    BTreeMap::new();
                for (n, (index, kind, source)) in self.clipboard.clips.iter().enumerate() {
                    let Some(t) = project
                        .timeline
                        .tracks
                        .get(*index)
                        .filter(|t| t.kind == *kind)
                    else {
                        self.record_action_error("Paste needs matching tracks".into());
                        return;
                    };
                    let mut c = source.clone();
                    let Some(start) =
                        now.checked_add(source.timeline_start - self.clipboard.anchor_us)
                    else {
                        self.record_action_error("Paste exceeds timeline".into());
                        return;
                    };
                    c.timeline_start = start;
                    c.id = self.engine.fresh_clip_id(&format!("paste_{n}"));
                    ids.insert(c.id.clone());
                    for (j, e) in c.effects.iter_mut().enumerate() {
                        e.id = self
                            .engine
                            .fresh_effect_id(&format!("{}_fx_{j}", c.id.as_str()));
                    }
                    c.audio.crossfade_out = None;
                    c.link_group = source.link_group.as_ref().map(|g| {
                        if let Some(existing) = groups.get(g) {
                            return existing.clone();
                        }
                        let fresh = self.engine.fresh_link_group_id(&format!("paste_{n}_link"));
                        groups.insert(g.clone(), fresh.clone());
                        fresh
                    });
                    commands.push(EditCommand::OverwriteClip {
                        track_id: t.id.clone(),
                        clip: Box::new(c),
                    });
                }
                next_selection = Some(ids);
                "Paste"
            }
        };
        if !commands.is_empty()
            && self
                .apply_transaction(Transaction::new(label, EditSource::Human, commands))
                .is_ok()
        {
            if let Some(b) = replacement {
                self.clipboard = b;
            }
            if let Some(ids) = next_selection {
                self.selected_clips = ids;
            }
        }
    }
}
