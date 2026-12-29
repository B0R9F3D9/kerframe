use crate::app::App;
use crate::panes::telemetry::{Panel, Paused, bytes};
use crate::protocol::Message;
use iced::{Subscription, Task};
use std::sync::{Arc, atomic::Ordering};

impl App {
    pub(crate) fn hud_active(&self) -> bool {
        self.transport.is_playing()
            || self.preview_controller.is_interactive_scrub()
            || self.active_interactive_edit().is_some()
            || self.hud.jobs.active_count() > 0
            || (self.hud.panel == Some(Panel::Drawer)
                && self.hud.seen.load(Ordering::Acquire) != self.hud.store.generation())
    }

    pub(crate) fn hud_subscription(&self) -> Subscription<Message> {
        if self.hud_active() {
            iced::time::every(std::time::Duration::from_millis(333)).map(|_| Message::TelemetryTick)
        } else {
            iced::window::frames()
                .with(Paused(
                    Arc::clone(&self.hud.store),
                    Arc::clone(&self.hud.seen),
                ))
                .filter_map(|(p, _)| {
                    (p.0.generation() != p.1.load(Ordering::Acquire))
                        .then_some(Message::TelemetryTick)
                })
        }
    }

    pub(crate) fn hud_event(&mut self, m: &Message) -> Task<Message> {
        let jobs = &self.hud.jobs;

        match m {
            Message::ToggleTelemetry | Message::ToggleJobs => {
                let panel = if *m == Message::ToggleTelemetry {
                    Panel::Drawer
                } else {
                    Panel::Jobs
                };
                self.hud.panel = (self.hud.panel != Some(panel)).then_some(panel);

                self.hud.refresh()
            }
            Message::CloseHud => self.hud.panel = None,
            Message::ClearFinished => jobs.clear_finished(),
            Message::CancelJob(id) => jobs.cancel(*id),
            Message::PurgeMemory => {
                let gpu = self.gpu_slot.current();
                let preview = self.preview.clone();
                return Task::perform(
                    async move {
                        tokio::task::spawn_blocking(move || {
                            gpu.map_or(0, |g| g.purge_l1_cache())
                                + preview.map_or(0, |p| p.purge_l2())
                        })
                        .await
                        .unwrap_or_default()
                    },
                    Message::MemoryPurged,
                );
            }
            Message::MemoryPurged(n) => {
                self.hud.refresh();

                self.notify(format!("Freed {} of RAM/VRAM", bytes(*n)), None);
            }
            Message::TelemetryTick => self.hud.refresh(),
            _ => {}
        }
        Task::none()
    }
}
