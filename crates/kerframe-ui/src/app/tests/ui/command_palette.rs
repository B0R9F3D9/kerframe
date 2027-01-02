use crate::app::App;
use crate::app::tests::{ensure_test_fonts, test_app_with_project, test_renderer};
use crate::modals::command_palette::*;
use crate::modals::settings::tabs::keymaps;
use crate::modals::settings::{SettingsField, SettingsTab as Tab};
use crate::panes::browser::Event as BrowserEvent;
use crate::protocol::Message as M;
use iced::advanced::layout;
use iced::advanced::widget::{Operation, Tree, operation::Focusable};
use iced::futures::StreamExt;
use iced::keyboard::{
    Event as Keyboard, Key, Location, Modifiers,
    key::{Code, Named, Physical},
};
use iced::{Element, Point, Rectangle};
use kerframe_core::settings::AppSettings as Settings;
use kerframe_design::theme::ThemeRegistry;

struct FocusProbe {
    target: iced::widget::Id,
    bounds: Option<Rectangle>,
    focused: bool,
}

impl Operation for FocusProbe {
    fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn Operation)) {
        operate(self);
    }
    fn focusable(
        &mut self,
        id: Option<&iced::widget::Id>,
        bounds: Rectangle,
        state: &mut dyn Focusable,
    ) {
        if id == Some(&self.target) {
            self.bounds = Some(bounds);
            self.focused = state.is_focused();
        }
    }
}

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
    assert!(a.palette.open, "open {q}");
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
    assert_eq!(a.preview_scale, kerframe_session::PreviewScale::Half);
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

#[test]
fn palette_settings_apply_without_modal_and_close_releases_results() {
    let mut a = editor();
    let old = a.settings.appearance.waveform_style;
    run(&mut a, "toggle waveform style");
    assert_ne!(a.settings.appearance.waveform_style, old);
    run(&mut a, "vegas pro");
    assert_eq!(
        a.settings.keymap_layout,
        kerframe_core::settings::KeymapLayout::Vegas
    );
    assert!(a.settings_modal.is_none());
    let _ = a.update(M::Browser(BrowserEvent::Options));
    assert!(a.browser.options_open());
    send(&mut a, Event::Toggle);
    assert!(!a.browser.options_open());
    send(&mut a, Event::Query("theme".into()));
    let _ = a.open_settings();
    assert!(
        !a.palette.open
            && a.palette.query.is_empty()
            && a.palette.commands.is_empty()
            && a.palette.results.is_empty()
    );
    assert_eq!(a.palette.mru.len(), 2);
}

#[test]
fn physical_navigation_repeat_and_unassigned_chords() {
    let settings = Settings::default();
    for action in [
        "add_video_track",
        "add_audio_track",
        "add_text_track",
        "export_still",
    ] {
        assert_eq!(keymaps::effective_chord(&settings, action), None);
        assert_eq!(keymaps::conflict_for(&settings, action, ""), None);
    }
    let toggle = keymaps::effective_chord(&settings, "command_palette").unwrap_or_default();
    let mut event = press(
        Key::Character("p".into()),
        Modifiers::COMMAND | Modifiers::SHIFT,
    );
    if let iced::Event::Keyboard(Keyboard::KeyPressed { repeat, .. }) = &mut event {
        *repeat = true;
    }
    assert_eq!(key(event, &toggle), None);
    for (c, code, step) in [("т", Code::KeyN, 1), ("з", Code::KeyP, -1)] {
        let mut event = press(Key::Character(c.into()), Modifiers::CTRL);
        if let iced::Event::Keyboard(Keyboard::KeyPressed { physical_key, .. }) = &mut event {
            *physical_key = Physical::Code(code);
        }
        assert_eq!(key(event, &toggle), Some(Event::Move(step)));
    }
    let mut a = editor();
    a.viewport_size = iced::Size::new(2200., 1200.);
    a.tokens.ui_scale = 4.;
    assert_eq!(a.palette_scale(), 4.);
}

#[test]
fn gap_requires_valid_ripple_and_split_requires_writable_track()
-> Result<(), Box<dyn std::error::Error>> {
    use kerframe_core::{Clip, Project, TextClipData, Track, TrackKind};
    fn project(tracks: &[(&str, &[(&str, i64, i64)], bool)]) -> Project {
        let mut project = Project::new(Default::default());
        for (name, clips, locked) in tracks {
            let mut track = Track::new((*name).into(), TrackKind::OverlayText, *name);
            track.locked = *locked;
            for (id, start, duration) in *clips {
                track.push_clip(Clip::new_text(
                    (*id).into(),
                    TextClipData::plain(*id),
                    *start,
                    *duration,
                ));
            }
            project.push_track(track);
        }
        project
    }
    let disabled = |a: &App, id: &str| {
        a.palette_commands()
            .into_iter()
            .any(|c| c.id == id && c.reason.is_some())
    };
    let mut a = test_app_with_project(project(&[
        ("target", &[("next", 2_000_000, 1_500_000)], false),
        (
            "other",
            &[("before", 0, 1_500_000), ("after", 2_500_000, 1_000_000)],
            false,
        ),
    ]))?;
    a.show_welcome = false;
    let _ = a.update(M::Seek(1_000_000));
    let _ = a.update(M::Select(Some("before".into())));
    assert!(!disabled(&a, "edit: split at playhead"));
    assert!(disabled(&a, "edit: ripple delete gap at playhead"));
    a.set_track_locked("other".into(), true);
    assert!(disabled(&a, "edit: split at playhead"));
    assert!(!disabled(&a, "edit: ripple delete gap at playhead"));
    run(&mut a, "ripple delete gap");
    assert_eq!(
        a.snapshot.project().timeline.tracks[0].clips[0].timeline_start,
        0,
        "{:?} {:?} {}",
        a.palette.mru,
        a.action_error,
        a.transport.playhead_us()
    );
    run(&mut a, "undo");
    assert_eq!(
        a.snapshot.project().timeline.tracks[0].clips[0].timeline_start,
        2_000_000
    );
    a.set_track_locked("other".into(), false);
    assert!(disabled(&a, "edit: ripple delete gap at playhead"));

    let mut a = test_app_with_project(project(&[
        ("target", &[("next", 2_000_000, 1_500_000)], false),
        ("other", &[("before", 0, 1_500_000)], false),
    ]))?;
    a.show_welcome = false;
    let _ = a.update(M::Seek(1_000_000));
    let _ = a.update(M::Select(Some("before".into())));
    assert!(!disabled(&a, "edit: ripple delete gap at playhead"));
    run(&mut a, "ripple delete gap");
    assert_eq!(
        a.snapshot.project().timeline.tracks[0].clips[0].timeline_start,
        0
    );
    Ok(())
}

#[test]
fn palette_click_keeps_query_focus_and_typing_works() -> Result<(), Box<dyn std::error::Error>> {
    ensure_test_fonts();
    let renderer = test_renderer()?;
    let size = iced::Size::new(1000., 800.);
    let mut a = editor();
    a.viewport_size = size;
    let task = a.update(M::Palette(Event::Toggle));
    assert!(a.palette.open);
    send(&mut a, Event::Query("undo".into()));
    let mut element: Element<'_, M> = a.view();
    let mut tree = Tree::new(&element);
    let node = element.as_widget_mut().layout(
        &mut tree,
        &renderer,
        &layout::Limits::new(iced::Size::ZERO, size),
    );
    if let Some(mut stream) = iced_runtime::task::into_stream(task) {
        while let Some(action) = pollster::block_on(stream.next()) {
            if let iced_runtime::Action::Widget(mut operation) = action {
                element.as_widget_mut().operate(
                    &mut tree,
                    layout::Layout::new(&node),
                    &renderer,
                    &mut *operation,
                );
            }
        }
    }
    let input_id = iced::widget::Id::from(INPUT);
    let mut probe = FocusProbe {
        target: input_id,
        bounds: None,
        focused: false,
    };
    element
        .as_widget_mut()
        .operate(&mut tree, layout::Layout::new(&node), &renderer, &mut probe);
    assert!(probe.focused, "palette opens with a focused query input");
    let bounds = probe.bounds.ok_or("query input bounds")?;
    let s = a.palette_scale();
    let click = Point::new(
        bounds.x + bounds.width / 2.,
        bounds.y + bounds.height + (1. + 4. + 15.) * s,
    );
    let messages = {
        let mut messages = Vec::new();
        let mut shell = iced::advanced::Shell::new(&mut messages);
        element.as_widget_mut().update(
            &mut tree,
            &iced::Event::Mouse(iced::mouse::Event::ButtonPressed(iced::mouse::Button::Left)),
            layout::Layout::new(&node),
            iced::mouse::Cursor::Available(click),
            &renderer,
            &mut iced::advanced::clipboard::Null,
            &mut shell,
            &Rectangle::new(Point::ORIGIN, size),
        );
        messages
    };
    assert!(messages.is_empty(), "disabled row click: {messages:?}");
    let key = Key::Character("a".into());
    let event = iced::Event::Keyboard(Keyboard::KeyPressed {
        modified_key: key.clone(),
        key,
        physical_key: Physical::Code(Code::KeyA),
        location: Location::Standard,
        modifiers: Modifiers::NONE,
        text: Some("a".into()),
        repeat: false,
    });
    let mut messages = Vec::new();
    let captured = {
        let mut shell = iced::advanced::Shell::new(&mut messages);
        element.as_widget_mut().update(
            &mut tree,
            &event,
            layout::Layout::new(&node),
            iced::mouse::Cursor::Available(click),
            &renderer,
            &mut iced::advanced::clipboard::Null,
            &mut shell,
            &Rectangle::new(Point::ORIGIN, size),
        );
        shell.is_event_captured()
    };
    assert!(captured);
    assert!(
        messages
            .iter()
            .any(|message| matches!(message, M::Palette(Event::Query(query)) if query == "undoa")),
        "typing after a palette click must update the query: {messages:?}"
    );
    Ok(())
}
