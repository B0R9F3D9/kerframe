//! Shared session config persistence scheduling used by browser, import and project I/O.

use super::super::App;

impl App {
    pub(in crate::app) fn schedule_settings_save(&self) {
        if let Some(writer) = &self.settings_writer {
            writer.submit(self.settings.clone());
        }
    }

    pub(in crate::app) fn schedule_layout_save(&self) {
        if let Some(writer) = &self.layout_writer {
            writer.submit(self.layout.clone());
        }
    }
}
