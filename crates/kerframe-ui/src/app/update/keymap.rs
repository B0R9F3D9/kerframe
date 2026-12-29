use crate::app::update_support::custom_shortcut;
use crate::protocol::Message;
use std::collections::BTreeMap;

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
