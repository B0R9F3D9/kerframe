//! Shell panels, splitters, context menus, Welcome and project modal dialogs.

use crate::app::Action;
use crate::app::Message;
#[cfg(test)]
use crate::protocol::SplitterKind;

mod menu_entries;

pub(crate) fn top_menu_cmd_hint(key: &str) -> String {
    if cfg!(target_os = "macos") {
        format!("⌘{key}")
    } else {
        format!("Ctrl+{key}")
    }
}

pub(crate) fn top_menu_shift_hint(key: &str) -> String {
    format!("Shift+{key}")
}

pub(crate) fn top_menu_file_groups() -> Vec<TopMenuGroup> {
    vec![
        vec![
            ("New Project", Message::NewProject, None, None),
            ("Open…", Message::OpenProject, None, None),
            (
                "Open Recent",
                Message::OpenRecentMenu,
                None,
                Some("›".to_owned()),
            ),
        ],
        vec![
            ("Save", Message::RequestSave, None, None),
            ("Save As…", Message::RequestSaveAs, None, None),
        ],
        vec![(
            "Project Settings…",
            Message::OpenProjectSettings,
            None,
            None,
        )],
        vec![
            ("Export…", Message::Action(Action::Export), None, None),
            (
                "Export Still Frame…",
                Message::Action(Action::ExportStill),
                None,
                None,
            ),
            ("Open Logs Folder", Message::OpenLogs, None, None),
            (
                "Export Diagnostic Bundle…",
                Message::ExportDiagnostics,
                None,
                None,
            ),
        ],
    ]
}

pub(crate) fn top_menu_edit_groups() -> Vec<TopMenuGroup> {
    vec![
        vec![
            ("Undo", Message::Undo, None, None),
            ("Redo", Message::Redo, None, None),
        ],
        vec![
            ("Cut", Message::Action(Action::Cut), None, None),
            ("Copy", Message::Action(Action::Copy), None, None),
            ("Paste", Message::Action(Action::Paste), None, None),
        ],
        vec![
            (
                "Copy Attributes",
                Message::Action(Action::CopyAttributes),
                None,
                None,
            ),
            (
                "Paste Attributes",
                Message::Action(Action::PasteAttributes),
                None,
                None,
            ),
        ],
    ]
}

pub(crate) fn format_recovery_time(ts: u64) -> String {
    let Ok(timestamp) = i64::try_from(ts) else {
        return ts.to_string();
    };
    let Ok(datetime) = time::OffsetDateTime::from_unix_timestamp(timestamp) else {
        return ts.to_string();
    };
    datetime
        .format(time::macros::format_description!(
            "[year]-[month]-[day] [hour]:[minute]:[second] UTC"
        ))
        .unwrap_or_else(|_| ts.to_string())
}

pub(crate) const FPS: [(&str, u32, u32); 8] = [
    ("23.976", 24000, 1001),
    ("24", 24, 1),
    ("25", 25, 1),
    ("29.97", 30000, 1001),
    ("30", 30, 1),
    ("50", 50, 1),
    ("59.94", 60000, 1001),
    ("60", 60, 1),
];

pub(crate) type TopMenuEntry = (&'static str, Message, Option<bool>, Option<String>);
pub(crate) type TopMenuGroup = Vec<TopMenuEntry>;

#[cfg(test)]
mod tests;
