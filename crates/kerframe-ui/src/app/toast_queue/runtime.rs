use crate::app::editor_layout_metrics;
use crate::app::{
    App, Message,
    toast_queue::{Toast, ToastAction, ToastKind},
};
use crate::boot::platform::reveal;
use iced::{
    Element, Fill, Padding, Task,
    alignment::{Horizontal, Vertical},
    widget::{container, stack},
};
use kerframe_core::settings::ToastPosition::{
    BottomCenter, BottomLeft, BottomRight, TopCenter, TopLeft, TopRight,
};
use kerframe_design::widgets::toast::{ToastContent, ToastTone, toast_card};
use std::path::Path;
impl App {
    pub(crate) fn run_toast_action(&mut self, id: u64) -> Task<Message> {
        let can_undo = !self.edit_input_blocked();
        let Some(t) = self.notice.as_mut().filter(|t| t.id == id) else {
            return Task::none();
        };
        match &t.action {
            Some(ToastAction::Reveal(path)) => {
                let path = path.clone();
                self.dismiss_toast(id);
                Task::perform(
                    async move {
                        tokio::task::spawn_blocking(move || reveal(&path))
                            .await
                            .map_err(|e| e.to_string())?
                            .map_err(|e| e.to_string())
                    },
                    Message::Revealed,
                )
            }
            Some(ToastAction::CopyError) => {
                t.copied = true;
                iced::clipboard::write(t.message.clone())
            }
            Some(ToastAction::RelinkMedia) => self.begin_relink_dialog(),
            Some(ToastAction::Undo { revision })
                if *revision == self.snapshot.revision() && can_undo =>
            {
                self.dismiss_toast(id);
                let _ = self.undo();
                Task::none()
            }
            _ => Task::none(),
        }
    }
}

impl App {
    fn toast_content<'a>(&self, t: &'a Toast) -> ToastContent<'a> {
        let tone = match t.kind {
            ToastKind::Error => ToastTone::Error,
            ToastKind::Warning => ToastTone::Warning,
            ToastKind::Success => ToastTone::Success,
            ToastKind::Info => ToastTone::Info,
        };
        ToastContent {
            id: t.id,
            message: &t.message,
            detail: t.detail.as_deref(),
            tone,
            repeats: t.repeats.as_deref(),
            action_label: t
                .action
                .as_ref()
                .map(|action| if t.copied { "Copied" } else { action.label() }),
            lifetime: t.lifetime,
            hovered: self.toast_hover_owner.is_some(),
        }
    }

    pub(crate) fn toast<'a>(&'a self, base: Element<'a, Message>) -> Element<'a, Message> {
        let Some(t) = self.notice.as_ref() else {
            return base;
        };
        if self.toast_hidden() {
            return base;
        }
        let s = self.tokens.ui_scale;
        let pos = self.settings.appearance.toast_position;
        let x = match pos {
            TopLeft | BottomLeft => Horizontal::Left,
            TopCenter | BottomCenter => Horizontal::Center,
            _ => Horizontal::Right,
        };
        let y = match pos {
            TopLeft | TopRight | TopCenter => Vertical::Top,
            _ => Vertical::Bottom,
        };
        let meter = if pos == BottomRight && !self.layout.timeline_collapsed {
            editor_layout_metrics(self.viewport_size, s, self.tokens.metrics.panel_gap).meter_width
        } else {
            0.
        };
        let available = (self.viewport_size.width - 28. * s - meter).max(0.);
        let max_width = (self.viewport_size.width * 0.36)
            .clamp(280. * s, 460. * s)
            .min(available);
        let toast = toast_card(
            &self.tokens,
            self.toast_content(t),
            max_width,
            Message::ToastAction(t.id),
            Message::ToastHover(t.id, true),
            Message::ToastHover(t.id, false),
            Message::DismissToast(t.id),
        );
        let layer = container(toast)
            .width(Fill)
            .height(Fill)
            .align_x(x)
            .align_y(y)
            .padding(
                Padding::from(14. * s)
                    .top(46. * s)
                    .bottom(36. * s)
                    .right(meter + 14. * s),
            );
        stack![base, layer].width(Fill).height(Fill).into()
    }
}

impl App {
    pub(crate) fn begin_relink_dialog(&mut self) -> Task<Message> {
        self.relink_generation = self.relink_generation.wrapping_add(1);
        let generation = self.project_generation;
        let directory = self.project_dir.clone().or_else(|| {
            self.project_path
                .as_ref()
                .and_then(|path| path.parent().map(Path::to_path_buf))
        });
        Task::perform(
            async move {
                let mut dialog = rfd::AsyncFileDialog::new()
                    .add_filter(
                        "Media",
                        &[
                            "mp4", "mov", "mkv", "webm", "avi", "m4v", "mp3", "wav", "flac", "aac",
                            "ogg", "m4a", "png", "jpg", "jpeg", "webp", "bmp", "tif", "tiff",
                            "cube",
                        ],
                    )
                    .set_title("Relink Missing Media");
                if let Some(directory) = directory {
                    dialog = dialog.set_directory(directory);
                }
                let path = dialog
                    .pick_file()
                    .await
                    .map(|handle| handle.path().to_path_buf());
                Message::RelinkPickFinished { generation, path }
            },
            |message| message,
        )
    }
}

#[cfg(test)]
mod tests;
