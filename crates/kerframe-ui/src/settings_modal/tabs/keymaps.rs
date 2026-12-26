//! Keymaps tab: layout preset, action search, override editing and conflict highlighting.

use iced::Element;
use iced::widget::{Column, button, row, text};
use iced::{Alignment, Length};

use crate::fonts;
use crate::settings_modal::layout;
use crate::settings_modal::{SettingsField, SettingsMessage, SettingsModalState};
use crate::style;
use crate::theme::ThemeTokens;
use kerframe_core::{AppSettings, KeymapLayout};

/// `(action id, label, PremiereResolve default, Vegas default)`.
const KEYMAP_ACTIONS: &[(&str, &str, &str, &str)] = &[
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

pub(super) fn view<'a>(
    state: &'a SettingsModalState,
    tokens: &'a ThemeTokens,
) -> Element<'a, SettingsMessage> {
    let s = tokens.ui_scale;
    let settings = &state.draft;
    let layout_choices = row![
        layout::option_button(
            tokens,
            "Premiere / Resolve",
            settings.keymap_layout == KeymapLayout::PremiereResolve,
            SettingsMessage::SetKeymapLayout(KeymapLayout::PremiereResolve),
        ),
        layout::option_button(
            tokens,
            "Vegas",
            settings.keymap_layout == KeymapLayout::Vegas,
            SettingsMessage::SetKeymapLayout(KeymapLayout::Vegas),
        ),
    ]
    .spacing(4.0 * s);
    let preset_card = layout::card(
        tokens,
        "Layout Preset",
        "Switches default chords for every action without discarding custom overrides.",
        layout::row(
            tokens,
            "Keymap layout",
            "PremiereResolve uses C for Razor; Vegas uses S.",
            layout_choices.into(),
        ),
    );

    let search = state
        .text(SettingsField::KeymapSearch)
        .trim()
        .to_ascii_lowercase();
    let actions = action_rows(settings);
    let mut list = Column::new().spacing(4.0 * s).width(Length::Fill);
    let mut shown = 0usize;
    for action in actions {
        let label = action_label(&action);
        let chord = effective_chord(settings, &action).unwrap_or_default();
        if !search.is_empty()
            && !action.to_ascii_lowercase().contains(&search)
            && !label.to_ascii_lowercase().contains(&search)
            && !chord.to_ascii_lowercase().contains(&search)
        {
            continue;
        }
        shown += 1;
        let conflict = conflict_for(settings, &action, &chord);
        let chord_color = if conflict.is_some() {
            tokens.ui.danger
        } else {
            tokens.ui.text_primary
        };
        let mut details = Column::new()
            .spacing(1.0 * s)
            .width(Length::Fill)
            .push(
                text(label)
                    .size(style::FONT_CONTROL * s)
                    .font(fonts::GEIST)
                    .color(tokens.ui.text_primary.to_iced()),
            )
            .push(
                text(format!("{}  ·  {}", action, chord))
                    .size(style::FONT_HUD * s)
                    .font(fonts::GEIST_MONO)
                    .color(chord_color.to_iced()),
            );
        if let Some(other) = conflict {
            details = details.push(
                text(format!("Conflict with {other} ({})", action_label(&other)))
                    .size(style::FONT_HUD * s)
                    .font(fonts::GEIST)
                    .color(tokens.ui.danger.to_iced()),
            );
        } else if settings.keymap_overrides.contains_key(&action) {
            details = details.push(
                text("Custom override")
                    .size(style::FONT_HUD * s)
                    .font(fonts::GEIST)
                    .color(tokens.ui.accent.to_iced()),
            );
        }
        let edit_button = button(text("Edit").size(style::FONT_HUD * s).font(fonts::GEIST))
            .height(Length::Fixed(style::COMPACT_HEIGHT * s))
            .padding([0.0, 6.0 * s])
            .on_press(SettingsMessage::EditKeymapAction(action.clone()))
            .style(move |_, status| style::button_secondary(tokens, status));
        let mut row_widget = row![details, edit_button]
            .spacing(8.0 * s)
            .align_y(Alignment::Center)
            .width(Length::Fill);
        if settings.keymap_overrides.contains_key(&action) {
            row_widget = row_widget.push(
                button(text("Reset").size(style::FONT_HUD * s).font(fonts::GEIST))
                    .height(Length::Fixed(style::COMPACT_HEIGHT * s))
                    .padding([0.0, 6.0 * s])
                    .on_press(SettingsMessage::RemoveKeymapOverride(action))
                    .style(move |_, status| style::button_ghost(tokens, status)),
            );
        }
        list = list.push(row_widget);
    }
    if shown == 0 {
        list = list.push(
            text("No actions match the search.")
                .size(style::FONT_HUD * s)
                .font(fonts::GEIST)
                .color(tokens.ui.text_muted.to_iced()),
        );
    }
    let editor = Column::new()
        .spacing(8.0 * s)
        .push(layout::row(
            tokens,
            "Action",
            "Action identifier, for example razor or add_marker.",
            layout::text_field(state, tokens, SettingsField::KeymapAction, "razor", 190.0),
        ))
        .push(layout::row(
            tokens,
            "Chord",
            "Shortcut chord, for example C, Ctrl+Shift+E or Shift+Delete.",
            layout::text_field(state, tokens, SettingsField::KeymapChord, "C", 190.0),
        ))
        .push(layout::row(
            tokens,
            "Override editor",
            "Conflicting chords are rejected inline before settings.json is updated.",
            row![
                button(
                    text("Save Override")
                        .size(style::FONT_CONTROL * s)
                        .font(fonts::GEIST),
                )
                .height(Length::Fixed(style::CONTROL_HEIGHT * s))
                .padding([0.0, 8.0 * s])
                .on_press(SettingsMessage::SaveKeymapOverride)
                .style(move |_, status| style::button_primary(tokens, status)),
                button(
                    text("Clear Fields")
                        .size(style::FONT_CONTROL * s)
                        .font(fonts::GEIST),
                )
                .height(Length::Fixed(style::CONTROL_HEIGHT * s))
                .padding([0.0, 8.0 * s])
                .on_press(SettingsMessage::CancelKeymapEdit)
                .style(move |_, status| style::button_ghost(tokens, status)),
            ]
            .spacing(6.0 * s)
            .into(),
        ))
        .into();

    Column::new()
        .spacing(12.0 * s)
        .width(Length::Fill)
        .push(preset_card)
        .push(layout::card(
            tokens,
            "Action Bindings",
            "Search or edit actions; custom overrides are stored in keymap_overrides.",
            Column::new()
                .spacing(8.0 * s)
                .push(layout::row(
                    tokens,
                    "Search actions",
                    "Filter by action name, identifier or chord.",
                    layout::text_field(
                        state,
                        tokens,
                        SettingsField::KeymapSearch,
                        "Search…",
                        260.0,
                    ),
                ))
                .push(list)
                .into(),
        ))
        .push(layout::card(
            tokens,
            "Override Editor",
            "Unknown actions remain preserved and are resolved by the future keymap engine.",
            editor,
        ))
        .into()
}
