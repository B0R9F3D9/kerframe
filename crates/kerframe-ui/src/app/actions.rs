use super::*;
use iced::keyboard::{
    Event, Key, Modifiers,
    key::{Code, Named, Physical},
};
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
    ExportStill,
    Whole,
}
pub(super) fn shortcut(event: iced::Event) -> Option<Message> {
    const NONE: Modifiers = Modifiers::empty();
    const CMD: Modifiers = Modifiers::COMMAND;
    const ALT: Modifiers = Modifiers::ALT;
    const SHIFT: Modifiers = Modifiers::SHIFT;
    const CMD_SHIFT: Modifiers = Modifiers::COMMAND.union(Modifiers::SHIFT);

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

    match (key, modifiers) {
        (Key::Named(Named::Escape), NONE) => return Some(Message::Action(Action::Close)),
        (Key::Named(Named::Delete | Named::Backspace), NONE) => {
            return Some(Message::Action(Action::Delete));
        }
        _ => {}
    }

    let Physical::Code(code) = physical_key else {
        return None;
    };

    #[cfg(target_os = "macos")]
    let modifiers = if modifiers.contains(Modifiers::CTRL) && !modifiers.contains(CMD) {
        (modifiers - Modifiers::CTRL) | CMD
    } else {
        modifiers
    };
    let msg = match (code, modifiers) {
        (Code::Enter, NONE) => Message::Browser(browser::Event::OpenSelection),
        (Code::Space, NONE) => Message::TogglePlayback,
        (Code::KeyC, NONE) => Message::SetTimelineTool(TimelineTool::Razor),
        (Code::KeyV, NONE) => Message::SetTimelineTool(TimelineTool::Move),
        (Code::KeyC, CMD) => Message::Action(Action::Copy),
        (Code::KeyX, CMD) => Message::Action(Action::Cut),
        (Code::KeyV, CMD) => Message::Action(Action::Paste),
        (Code::KeyX, ALT) => Message::Action(Action::Clear),
        (Code::KeyA, NONE) => Message::Action(Action::Forward),
        (Code::KeyD, NONE) => Message::Action(Action::Toggle),
        (Code::KeyI, NONE) => Message::Action(Action::In),
        (Code::KeyO, NONE) => Message::Action(Action::Out),
        (Code::KeyS, CMD) => Message::RequestSave,
        (Code::KeyS, CMD_SHIFT) => Message::RequestSaveAs,
        (Code::KeyO, CMD) => Message::OpenProject,
        (Code::KeyN, CMD) => Message::NewProject,
        (Code::KeyZ, CMD) => Message::Undo,
        (Code::KeyZ, CMD_SHIFT) => Message::Redo,
        (Code::Digit1, CMD) => Message::SetPreviewScale(PreviewScale::Full),
        (Code::Digit2, CMD) => Message::SetPreviewScale(PreviewScale::Half),
        (Code::Digit3, CMD) => Message::SetPreviewScale(PreviewScale::Quarter),
        (Code::Digit4, CMD) => Message::SetPreviewScale(PreviewScale::Eighth),
        (Code::Digit1, SHIFT) => Message::TogglePanel(PanelKind::Left),
        (Code::Digit2, SHIFT) => Message::TogglePanel(PanelKind::Inspector),
        (Code::Digit3, SHIFT) => Message::TogglePanel(PanelKind::Timeline),
        _ => return None,
    };

    Some(msg)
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
                self.panel_menu = None;
                self.media_menu = None;
                self.browser.options = false;
                self.close_top_menu();
                self.project_settings = None;
                self.bin_rename = None;
                if self.show_welcome {
                    self.show_welcome = false;
                }
                if self.unsaved_prompt.is_some() {
                    self.unsaved_prompt = None;
                }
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
            Action::ExportStill => return,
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
                let mut source_group_counts: BTreeMap<kerframe_core::LinkGroupId, usize> =
                    BTreeMap::new();
                for (_, _, source) in &self.clipboard.clips {
                    if let Some(group) = &source.link_group {
                        *source_group_counts.entry(group.clone()).or_default() += 1;
                    }
                }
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
                    c.link_group = source.link_group.as_ref().and_then(|g| {
                        if source_group_counts.get(g).copied().unwrap_or(0) < 2 {
                            return None;
                        }
                        if let Some(existing) = groups.get(g) {
                            return Some(existing.clone());
                        }
                        let fresh = self.engine.fresh_link_group_id(&format!("paste_{n}_link"));
                        groups.insert(g.clone(), fresh.clone());
                        Some(fresh)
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
