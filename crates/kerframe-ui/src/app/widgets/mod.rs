//! App-bound adapters over the standalone design controls plus the export modal.

pub mod export_modal;

use iced::Element;
use kerframe_design::widgets::controls;

use crate::app::App;
use crate::app::Message;

impl App {
    pub(crate) fn compact_button<'a>(
        &'a self,
        label: &'a str,
        active: bool,
        msg: Message,
    ) -> Element<'a, Message> {
        controls::compact_button(&self.tokens, label, active, msg)
    }

    pub(crate) fn icon_tooltip<'a>(
        &'a self,
        content: impl Into<Element<'a, Message>>,
        label: impl Into<String>,
    ) -> Element<'a, Message> {
        controls::icon_tooltip(&self.tokens, content, label)
    }

    pub(crate) fn segment_button<'a>(
        &'a self,
        label: &'a str,
        active: bool,
        msg: Message,
    ) -> Element<'a, Message> {
        controls::segment_button(&self.tokens, label, active, msg)
    }

    pub(crate) fn segment_button_enabled<'a>(
        &'a self,
        label: &'a str,
        active: bool,
        enabled: bool,
        msg: Message,
        tip: impl Into<String>,
    ) -> Element<'a, Message> {
        controls::segment_button_enabled(&self.tokens, label, active, enabled, msg, tip)
    }

    pub(crate) fn bypass_fx_button<'a>(
        &'a self,
        active: bool,
        enabled: bool,
    ) -> Element<'a, Message> {
        controls::bypass_fx_button(&self.tokens, active, enabled, Message::ToggleBypassAllFx)
    }

    pub(crate) fn control_button<'a>(
        &'a self,
        label: &'a str,
        active: bool,
        enabled: bool,
        msg: Message,
    ) -> Element<'a, Message> {
        controls::control_button(&self.tokens, label, active, enabled, msg)
    }

    pub(crate) fn segment<'a>(&'a self, items: Element<'a, Message>) -> Element<'a, Message> {
        controls::segment(&self.tokens, items)
    }

    pub(crate) fn owned_compact_button<'a>(
        &'a self,
        label: String,
        active: bool,
        msg: Message,
    ) -> Element<'a, Message> {
        controls::owned_compact_button(&self.tokens, label, active, msg)
    }
}

impl App {
    pub(crate) fn menu_hint(label: &str, hint_override: Option<&str>) -> String {
        if let Some(hint) = hint_override {
            return hint.to_owned();
        }
        let key = match label {
            "New Project" => "N",
            "Open…" => "O",
            "Save" => "S",
            "Save As…" => "⇧S",
            "Undo" => "Z",
            "Redo" => "⇧Z",
            "Copy" => "C",
            "Cut" => "X",
            "Paste" => "V",
            _ => "",
        };
        if key.is_empty() {
            match label {
                "Set In" => "I",
                "Set Out" => "O",
                "Add Marker" => "M",
                "Enable / Disable" => "D",
                "Delete" => "Del",
                _ => "",
            }
            .to_owned()
        } else if cfg!(target_os = "macos") {
            format!("⌘{key}")
        } else {
            format!("Ctrl+{}", key.replace('⇧', "Shift+"))
        }
    }
}
