use super::View;
use super::{
    Alignment, AppSettings, F, Fill, M, Page, action, container, divider, fonts, input, reset, row,
    segments, style, text,
};
use kerframe_core::settings::KeymapLayout;
use kerframe_design::icons::Icon;
const TELEMETRY: &str = if cfg!(target_os = "macos") {
    "Shift+Super+T"
} else {
    "Ctrl+Shift+T"
};
const PALETTE: &str = if cfg!(target_os = "macos") {
    "Shift+Super+P"
} else {
    "Ctrl+Shift+P"
};
/// `(action id, label, PremiereResolve default, Vegas default)`.
pub(crate) const KEYMAP_ACTIONS: &[(&str, &str, &str, &str)] = &[
    ("telemetry_drawer", "Telemetry Drawer", TELEMETRY, TELEMETRY),
    ("command_palette", "Command Palette", PALETTE, PALETTE),
    ("add_video_track", "Add Video Track", "", ""),
    ("add_audio_track", "Add Audio Track", "", ""),
    ("add_text_track", "Add Text Track", "", ""),
    ("export_still", "Export Still Frame", "", ""),
    ("razor", "Razor / Split", "C", "S"),
    ("move", "Move / Select Tool", "V", "V"),
    ("add_marker", "Add Marker", "M", "M"),
    ("insert", "Insert Clip", ",", ","),
    ("overwrite", "Overwrite Clip", ".", "."),
    ("delete", "Delete", "Delete", "Delete"),
    (
        "ripple_delete",
        "Ripple Delete",
        "Shift+Delete",
        "Shift+Delete",
    ),
    ("copy", "Copy", "Ctrl+C", "Ctrl+C"),
    ("cut", "Cut", "Ctrl+X", "Ctrl+X"),
    ("paste", "Paste", "Ctrl+V", "Ctrl+V"),
    ("undo", "Undo", "Ctrl+Z", "Ctrl+Z"),
    ("redo", "Redo", "Ctrl+Shift+Z", "Ctrl+Shift+Z"),
    ("save", "Save", "Ctrl+S", "Ctrl+S"),
    ("export", "Export", "Ctrl+E", "Ctrl+E"),
];

#[must_use]
pub(crate) fn default_chord(layout: KeymapLayout, action: &str) -> Option<String> {
    KEYMAP_ACTIONS.iter().find_map(|(id, _, premiere, vegas)| {
        (*id == action).then(|| match layout {
            KeymapLayout::PremiereResolve => (*premiere).to_owned(),
            KeymapLayout::Vegas => (*vegas).to_owned(),
        })
    })
}

#[must_use]
pub(crate) fn effective_chord(settings: &AppSettings, action: &str) -> Option<String> {
    settings
        .keymap_overrides
        .get(action)
        .cloned()
        .or_else(|| default_chord(settings.keymap_layout, action))
        .filter(|s| !s.trim().is_empty())
}

#[must_use]
pub(crate) fn action_label(action: &str) -> String {
    KEYMAP_ACTIONS
        .iter()
        .find_map(|(id, label, _, _)| (*id == action).then(|| (*label).to_owned()))
        .unwrap_or_else(|| action.to_owned())
}

fn normalized_chord(chord: &str) -> String {
    chord.trim().to_ascii_lowercase()
}

/// Returns the other action already bound to `chord`, if any.
#[must_use]
pub(crate) fn conflict_for(settings: &AppSettings, action: &str, chord: &str) -> Option<String> {
    let wanted = normalized_chord(chord);
    if wanted.is_empty() {
        return None;
    }
    let mut actions: Vec<&str> = KEYMAP_ACTIONS.iter().map(|(id, _, _, _)| *id).collect();
    actions.extend(settings.keymap_overrides.keys().map(String::as_str));
    actions.sort_unstable();
    actions.dedup();
    actions.into_iter().find_map(|candidate| {
        if candidate == action {
            return None;
        }
        effective_chord(settings, candidate)
            .filter(|other| normalized_chord(other) == wanted)
            .map(|_| candidate.to_owned())
    })
}

fn action_rows(settings: &AppSettings) -> Vec<String> {
    let mut actions: Vec<String> = KEYMAP_ACTIONS
        .iter()
        .map(|(id, _, _, _)| (*id).to_owned())
        .collect();
    for action in settings.keymap_overrides.keys() {
        if !actions.contains(action) {
            actions.push(action.clone());
        }
    }
    actions.sort();
    actions
}

pub(crate) fn view(p: &mut Page<'_>) {
    let (a, t) = (p.a, p.t);
    let s = t.ui_scale;
    let x = &a.draft;
    p.group("Keyboard Shortcuts");
    p.row(
        "Base preset",
        "Choose a familiar editing layout.",
        "premiere resolve vegas",
        reset(
            x.keymap_layout,
            p.defaults.keymap_layout,
            M::SetKeymapLayout,
        ),
        segments(
            t,
            [
                ("Premiere / Resolve", KeymapLayout::PremiereResolve),
                ("Vegas Pro", KeymapLayout::Vegas),
            ],
            x.keymap_layout,
            M::SetKeymapLayout,
        ),
    );
    p.modified |= !x.keymap_overrides.is_empty();
    keymap_search_row(p);
    let filter = a.text(F::KeymapSearch).to_lowercase();
    p.group("Bindings");
    let mut first = true;
    for id in action_rows(x) {
        let name = action_label(&id);
        let chord = effective_chord(x, &id).unwrap_or_default();
        let matches_filter = if a.keymap_search_exact {
            normalized_chord(&chord) == filter
        } else {
            format!("{name} {chord}").to_lowercase().contains(&filter)
        };
        if p.query.is_empty() && !matches_filter {
            continue;
        }
        if !p.matches(&name, &chord, "shortcut action hotkey") {
            continue;
        }
        if first {
            first = false;
            p.push(
                row![
                    text("Action").width(Fill).size(11. * s),
                    text("Shortcut").size(11. * s)
                ]
                .padding([6. * s, 6. * s])
                .into(),
            );
        }
        keymap_binding_row(p, id, s);
    }
}

fn keymap_search_row(p: &mut Page<'_>) {
    if !p.query.is_empty() {
        return;
    }
    let (a, t) = (p.a, p.t);
    let s = t.ui_scale;
    let recording = a.keymap_search_recording;
    let field: View<'_> = if recording {
        iced::widget::text_input("Press shortcut…", "")
            .size(12. * s)
            .width(300. * s)
            .padding([6. * s, 8. * s])
            .style(move |_, _| style::input_numeric(t, true))
            .into()
    } else {
        input(a, t, F::KeymapSearch, "Search actions or shortcuts…", 300.)
    };
    let key = iced::widget::button(container(Icon::Keyboard.view(16. * s)).center(Fill))
        .height(28. * s)
        .width(32. * s)
        .padding(0)
        .on_press(M::ToggleShortcutSearch)
        .style(move |_, status| {
            if recording {
                style::button_primary(t, status)
            } else {
                style::button_secondary(t, status)
            }
        });
    let hint = iced::widget::tooltip(
        key,
        text("Search by key combination").size(12. * s),
        iced::widget::tooltip::Position::Top,
    )
    .style(move |_| style::tooltip_box(t));
    p.push(
        row![field, hint]
            .align_y(Alignment::Center)
            .spacing(6. * s)
            .padding([12. * s, 0.])
            .into(),
    );
}

fn keymap_binding_row(p: &mut Page<'_>, id: String, s: f32) {
    let (a, t) = (p.a, p.t);
    let x = &a.draft;
    let name = action_label(&id);
    let chord = effective_chord(x, &id).unwrap_or_default();
    let editing = a.keymap_editing.as_deref();
    let conflict = editing.and_then(|current| conflict_for(x, current, a.text(F::KeymapChord)));
    let recording = editing == Some(&id);
    let warning = if recording {
        conflict.as_deref()
    } else if conflict.as_ref() == Some(&id) {
        editing
    } else {
        None
    };
    let mut line = row![text(name).size(13. * s).width(Fill)]
        .align_y(Alignment::Center)
        .spacing(10. * s);
    if let Some(other) = warning {
        line = line.push(
            text(format!("Conflicts with {}", action_label(other)))
                .color(t.ui.warning.to_iced())
                .size(12. * s),
        );
    }
    let badge = container(
        text(if recording {
            "Press keys…".into()
        } else if chord.is_empty() {
            "Unassigned".into()
        } else {
            chord
        })
        .font(fonts::GEIST_MONO)
        .size(11. * s),
    )
    .padding([4. * s, 8. * s])
    .style(move |_| {
        let mut b = style::card_surface(t);
        b.border.color = t.ui.border_strong.to_iced();
        b
    });
    let edit = iced::widget::button(line.push(badge).height(Fill))
        .height(40. * s)
        .padding([0., 6. * s])
        .width(Fill)
        .on_press(M::EditKeymapAction(id.clone()))
        .style(move |_, status| style::button_ghost(t, status));
    let mut r = row![edit].align_y(Alignment::Center);
    if x.keymap_overrides.contains_key(&id) {
        r = r.push(action(t, "Reset", Some(M::RemoveKeymapOverride(id)), true));
    }
    p.push(r.into());
    p.push(divider(t, false));
}
