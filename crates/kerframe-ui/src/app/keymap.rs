//! Keyboard shortcut resolution and editing keymap helpers.

use crate::commands::Action;
use crate::modals::settings::SettingsMessage;
use crate::panes::browser;
use crate::panes::timeline::TimelineTool;
use crate::protocol::{Message, PanelKind};
use iced::keyboard::{
    Event, Key, Modifiers,
    key::{Code, Named, Physical},
};
use kerframe_core::TrackKind;
use kerframe_session::PreviewScale;
use std::collections::BTreeMap;

/// A consumed shortcut with no action suppresses a displaced built-in binding.
pub(crate) fn custom_shortcut(
    chord: &str,
    vegas: bool,
    bindings: &BTreeMap<String, String>,
) -> Option<Option<Message>> {
    let mut displaced = false;

    for &(id, _, standard, alternate) in crate::modals::settings::tabs::keymaps::KEYMAP_ACTIONS {
        let default = if vegas { alternate } else { standard };
        let effective = bindings.get(id).map_or(default, String::as_str);

        if !effective.eq_ignore_ascii_case(chord) {
            displaced |= standard.eq_ignore_ascii_case(chord);
            continue;
        }
        return Some(Some(match id {
            "telemetry_drawer" => Message::ToggleTelemetry,
            "command_palette" => Message::Palette(crate::modals::command_palette::Event::Toggle),
            "add_video_track" => Message::AddTrack(TrackKind::Video),
            "add_audio_track" => Message::AddTrack(TrackKind::Audio),
            "add_text_track" => Message::AddTrack(TrackKind::OverlayText),
            "export_still" => Message::Action(Action::ExportStill),
            "razor" if vegas => Message::SplitSelected,
            "razor" => Message::SetTimelineTool(TimelineTool::Razor),
            "move" => Message::SetTimelineTool(TimelineTool::Move),
            "add_marker" => Message::Action(Action::AddMarker),
            "insert" | "overwrite" => Message::Browser(browser::Event::Place(id == "insert")),
            "delete" => Message::Action(Action::Delete),
            "ripple_delete" => Message::Action(Action::RippleDelete),
            "copy" => Message::Action(Action::Copy),
            "cut" => Message::Action(Action::Cut),
            "paste" => Message::Action(Action::Paste),
            "undo" => Message::Undo,
            "redo" => Message::Redo,
            "save" => Message::RequestSave,
            "export" => Message::Action(Action::Export),
            _ => return None,
        }));
    }
    displaced.then_some(None)
}

pub(crate) fn shortcut(event: iced::Event) -> Option<Message> {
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
        (Key::Named(Named::Delete | Named::Backspace), SHIFT) => {
            return Some(Message::Action(Action::RippleDelete));
        }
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
        (Code::KeyL, CMD) => Message::Action(Action::ToggleLinkGroup),
        (Code::KeyI, NONE) => Message::Action(Action::In),
        (Code::KeyO, NONE) => Message::Action(Action::Out),
        (Code::KeyS, CMD) => Message::RequestSave,
        (Code::KeyS, CMD_SHIFT) => Message::RequestSaveAs,
        (Code::KeyO, CMD) => Message::OpenProject,
        (Code::KeyN, CMD) => Message::NewProject,
        (Code::KeyZ, CMD) => Message::Undo,
        (Code::KeyZ, CMD_SHIFT) => Message::Redo,
        (Code::Comma, CMD) => Message::Settings(SettingsMessage::Open),
        (Code::Digit1, CMD) => Message::SetPreviewScale(PreviewScale::Full),
        (Code::Digit2, CMD) => Message::SetPreviewScale(PreviewScale::Half),
        (Code::Digit3, CMD) => Message::SetPreviewScale(PreviewScale::Quarter),
        (Code::Digit4, CMD) => Message::SetPreviewScale(PreviewScale::Eighth),
        (Code::KeyJ, NONE) => Message::ShuttleReverse,
        (Code::KeyK, NONE) => Message::ShuttleStop,
        (Code::KeyL, NONE) => Message::ShuttleForward,
        (Code::KeyM, NONE) => Message::Action(Action::AddMarker),
        (Code::KeyM, SHIFT) => Message::Action(Action::NextMarker),
        (Code::KeyM, CMD_SHIFT) => Message::Action(Action::PreviousMarker),
        (Code::Digit1, SHIFT) => Message::TogglePanel(PanelKind::Left),
        (Code::Digit2, SHIFT) => Message::TogglePanel(PanelKind::Inspector),
        (Code::Digit3, SHIFT) => Message::TogglePanel(PanelKind::Timeline),
        _ => return None,
    };

    Some(msg)
}

#[test]
fn recorded_shortcut_replaces_the_default_and_vegas_splits() {
    let mut bindings = BTreeMap::new();
    bindings.insert("save".to_owned(), "Ctrl+Alt+S".to_owned());

    assert_eq!(
        custom_shortcut("Ctrl+Alt+S", false, &bindings),
        Some(Some(Message::RequestSave))
    );

    assert_eq!(custom_shortcut("Ctrl+S", false, &bindings), Some(None));
    assert_eq!(
        custom_shortcut("S", true, &bindings),
        Some(Some(Message::SplitSelected))
    );

    assert_eq!(custom_shortcut("Space", true, &bindings), None);
}

#[test]
fn palette_shortcut_follows_override_in_both_layouts() {
    let mut bindings = BTreeMap::new();
    let default = if cfg!(target_os = "macos") {
        "Shift+Super+P"
    } else {
        "Ctrl+Shift+P"
    };
    let toggle = Some(Some(Message::Palette(
        crate::modals::command_palette::Event::Toggle,
    )));

    assert_eq!(custom_shortcut(default, false, &bindings), toggle);
    bindings.insert("command_palette".into(), "Alt+P".into());

    for vegas in [false, true] {
        assert_eq!(custom_shortcut(default, vegas, &bindings), Some(None));
        assert_eq!(custom_shortcut("Alt+P", vegas, &bindings), toggle);
    }
}

#[test]
fn telemetry_shortcut_respects_layout_and_rebinding() {
    let chord = if cfg!(target_os = "macos") {
        "Shift+Super+T"
    } else {
        "Ctrl+Shift+T"
    };

    for vegas in [false, true] {
        let mut bindings = BTreeMap::new();

        assert_eq!(
            custom_shortcut(chord, vegas, &bindings),
            Some(Some(Message::ToggleTelemetry))
        );
        bindings.insert("telemetry_drawer".into(), "Alt+T".into());

        assert_eq!(custom_shortcut(chord, vegas, &bindings), Some(None));
        assert_eq!(
            custom_shortcut("Alt+T", vegas, &bindings),
            Some(Some(Message::ToggleTelemetry))
        );
    }
}
