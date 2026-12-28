use crate::app::{App, Message, model::toast::ToastAction, panels};
use iced::Task;
impl App {
    pub(super) fn run_toast_action(&mut self, id: u64) -> Task<Message> {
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
                        tokio::task::spawn_blocking(move || panels::reveal(&path))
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
