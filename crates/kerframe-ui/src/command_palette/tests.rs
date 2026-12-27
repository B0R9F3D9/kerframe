use super::*;
use crate::{settings::Settings, theme::ThemeRegistry};
use iced::keyboard::{
    Event as Keyboard, Key, Location, Modifiers,
    key::{Code, Named, Physical},
};

fn editor() -> App {
    let mut a = App::from_settings(Settings::default(), ThemeRegistry::builtin());
    a.show_welcome = false;
    a
}
fn send(a: &mut App, e: Event) {
    let _ = a.update(M::Palette(e));
}
fn run(a: &mut App, q: &str) {
    send(a, Event::Toggle);
    send(a, Event::Query(q.to_owned()));
    send(a, Event::Run);
    assert!(!a.palette.open, "{q}");
}
#[test]
fn command_navigation_and_disabled_actions() {
    let mut a = editor();
    send(&mut a, Event::Toggle);
    let n = a.palette.results.len();
    assert!(n >= 100);
    let ids: std::collections::BTreeSet<_> = a.palette.commands.iter().map(|c| &c.id).collect();
    assert_eq!(ids.len(), n);
    send(&mut a, Event::Move(-1));
    assert_eq!(a.palette.selected, n - 1);
    assert!(a.palette.offset > 0.);
    send(&mut a, Event::Move(1));
    assert_eq!(a.palette.selected, 0);
    send(&mut a, Event::Move(9));
    assert_eq!(a.palette.selected, 9);
    send(&mut a, Event::Query("setti".into()));
    assert_eq!(a.palette.selected, 0);
    assert_eq!(
        a.palette.current().map(|c| c.label.as_str()),
        Some("settings: open settings")
    );
    send(&mut a, Event::Query("cache".into()));
    assert_eq!(
        a.palette.current().map(|c| c.label.as_str()),
        Some("cache: recalculate cache usage")
    );
    send(&mut a, Event::Query("undo".into()));
    assert_eq!(
        a.palette.current().and_then(|c| c.reason),
        Some("Nothing to undo")
    );
    let rev = a.snapshot.revision();
    send(&mut a, Event::Run);
    assert_eq!(a.snapshot.revision(), rev);
    assert!(a.palette.mru.is_empty() && a.palette.open);
    send(&mut a, Event::Close);
    assert!(!a.palette.open);
}
#[test]
fn commands_use_project_history_and_session_recency() {
    let mut a = editor();
    let tracks = a.snapshot.project().timeline.tracks.len();
    run(&mut a, "add video track");
    assert_eq!(a.snapshot.project().timeline.tracks.len(), tracks + 1);
    run(&mut a, "undo");
    assert_eq!(a.snapshot.project().timeline.tracks.len(), tracks);
    run(&mut a, "add marker");
    assert_eq!(a.snapshot.project().timeline.markers.len(), 1);
    run(&mut a, "ps12");
    assert_eq!(a.preview_scale, kerframe_render::PreviewScale::Half);
    run(&mut a, "tokyo night");
    assert_eq!(a.tokens.id, "tokyo-night");
    send(&mut a, Event::Toggle);
    assert_eq!(
        a.palette.current().map(|c| c.id.as_str()),
        Some("theme/tokyo-night")
    );
    send(&mut a, Event::Query("theme".into()));
    assert_eq!(
        a.palette.current().map(|c| c.id.as_str()),
        Some("theme/tokyo-night")
    );
}
fn press(k: Key, modifiers: Modifiers) -> iced::Event {
    iced::Event::Keyboard(Keyboard::KeyPressed {
        modified_key: k.clone(),
        key: k,
        physical_key: Physical::Code(Code::KeyP),
        location: Location::Standard,
        modifiers,
        text: None,
        repeat: false,
    })
}
#[test]
fn palette_consumes_editor_shortcuts_and_links_keymaps() {
    let mut a = editor();
    let default = keymaps::effective_chord(&a.settings, "command_palette").unwrap_or_default();
    assert_eq!(
        key(
            press(
                Key::Character("p".into()),
                Modifiers::COMMAND | Modifiers::SHIFT
            ),
            &default
        ),
        Some(Event::Close)
    );
    for ch in ["j", "k", "l", "d", "a", "i", "o", " "] {
        assert_eq!(
            key(
                press(Key::Character(ch.into()), Modifiers::empty()),
                &default
            ),
            None
        );
    }
    assert_eq!(
        key(
            press(Key::Named(Named::Escape), Modifiers::empty()),
            &default
        ),
        Some(Event::Close)
    );
    assert_eq!(
        key(press(Key::Named(Named::Enter), Modifiers::CTRL), &default),
        Some(Event::Rebind)
    );
    a.settings
        .keymap_overrides
        .insert("save".into(), "Alt+S".into());
    send(&mut a, Event::Toggle);
    send(&mut a, Event::Query("save".into()));
    send(&mut a, Event::Rebind);
    assert!(!a.palette.open);
    assert!(
        a.settings_modal
            .as_ref()
            .is_some_and(|m| m.tab == Tab::Keymaps
                && m.keymap_editing.as_deref() == Some("save")
                && m.text(SettingsField::KeymapChord) == "Alt+S")
    );
}
