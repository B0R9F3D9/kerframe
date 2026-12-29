use crate::app::{App, Message};
use crate::jobs::JobKind;
use crate::jobs::JobStatus;
use iced::{
    Element, Fill, Subscription, Task,
    widget::{button, column, container, mouse_area, opaque, row, scrollable, space, stack, text},
};
use kerframe_core::{HardwareSettings, MemoryLimit, TelemetrySnapshot, TelemetryStore};
use kerframe_design::widgets::sparkline::{SparklineRing, SparklineSample, SparklineSource};
use kerframe_design::{fonts, style};
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

mod drawer;
mod status_bar;
#[cfg(test)]
mod tests;

#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum Panel {
    Drawer,
    Jobs,
}

pub(crate) struct Hud {
    pub(crate) jobs: crate::jobs::BackgroundJobsState,
    pub(crate) store: Arc<TelemetryStore>,
    snapshot: TelemetrySnapshot,
    seen: Arc<AtomicU64>,
    recent_drop: bool,
    pub(crate) panel: Option<Panel>,
    pub(crate) probed: bool,
    pub(crate) usage: kerframe_media::CacheUsageSnapshot,
}

pub(crate) struct HudSparklineSource(pub Arc<TelemetryStore>);

impl SparklineSource for HudSparklineSource {
    fn generation(&self) -> u64 {
        self.0.generation()
    }

    fn frame_ring(&self) -> SparklineRing {
        convert_ring(&self.0.frame_ring())
    }
}

pub(crate) fn convert_ring(ring: &kerframe_core::FrameRing) -> SparklineRing {
    let mut samples = [SparklineSample::default(); 120];
    for (dst, src) in samples.iter_mut().zip(ring.samples.iter()) {
        *dst = SparklineSample {
            decode_us: src.decode_us,
            upload_us: src.upload_us,
            composite_us: src.composite_us,
            output_us: src.output_us,
            ui_us: src.ui_us,
        };
    }
    SparklineRing {
        samples,
        head: ring.head,
        len: ring.len,
    }
}

impl Hud {
    pub(crate) fn new(h: &HardwareSettings, jobs: crate::jobs::BackgroundJobsState) -> Self {
        let store = Arc::new(TelemetryStore::default());
        store.set_budget(1e6 / 60.);

        let mut hud = Self {
            jobs,
            snapshot: store.snapshot(),
            store,
            seen: Default::default(),
            recent_drop: false,
            panel: None,
            probed: false,
            usage: Default::default(),
        };
        hud.storage(h);
        hud
    }

    pub(crate) fn refresh(&mut self) {
        self.seen.store(self.store.generation(), Ordering::Release);

        let previous = self.snapshot.frame.dropped_frames;
        self.snapshot = self.store.snapshot();
        self.recent_drop = self.snapshot.frame.dropped_frames > previous;
    }

    pub(crate) fn storage(&mut self, h: &HardwareSettings) {
        self.store
            .update_meta(|m| m.zero_copy_policy = h.zero_copy_policy);
        let bytes = |x: MemoryLimit| x.mib().unwrap_or_default().saturating_mul(1 << 20);

        let mut disk = self.store.snapshot().caches.l3;
        let q = &h.l3_quotas;
        let c = &mut disk.categories;

        for (item, used, limit) in [
            (
                &mut c.audio_conform,
                self.usage.audio_conform_bytes,
                q.audio_conform,
            ),
            (&mut c.proxies, self.usage.proxies_bytes, q.proxies),
            (&mut c.thumbnails, self.usage.thumbnails_bytes, q.thumbnails),
            (
                &mut c.render_cache,
                self.usage.render_cache_bytes,
                MemoryLimit::Auto,
            ),
        ] {
            item.used_bytes = used;
            item.quota_bytes = bytes(limit)
        }
        disk.usage.used_bytes = self.usage.total_bytes();
        disk.usage.limit_bytes = bytes(h.l3_total_limit);

        self.store.publish_storage(bytes(h.l1_vram_limit), disk);

        self.refresh()
    }
}

#[derive(Clone)]
struct Paused(Arc<TelemetryStore>, Arc<AtomicU64>);
impl std::hash::Hash for Paused {
    fn hash<H: std::hash::Hasher>(&self, h: &mut H) {
        Arc::as_ptr(&self.0).hash(h);
        Arc::as_ptr(&self.1).hash(h)
    }
}

impl App {
    fn hud_active(&self) -> bool {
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

    fn mono<'a>(&self, v: impl Into<String>) -> iced::widget::Text<'a> {
        text(v.into())
            .font(fonts::GEIST_MONO)
            .size(style::FONT_HUD * self.tokens.ui_scale)
            .color(self.tokens.ui.text_secondary.to_iced())
    }

    fn hud_button(&self, label: &str, msg: Message) -> Element<'_, Message> {
        button(
            self.mono(label)
                .color(self.tokens.ui.text_primary.to_iced()),
        )
        .padding([3. * self.tokens.ui_scale, 6. * self.tokens.ui_scale])
        .style(|_, status| style::button_ghost(&self.tokens, status))
        .on_press(msg)
        .into()
    }

    pub(crate) fn hud_layer<'a>(&'a self, editor: Element<'a, Message>) -> Element<'a, Message> {
        let Some(panel) = self.hud.panel else {
            return editor;
        };
        let s = self.tokens.ui_scale;
        let content = match panel {
            Panel::Drawer => self.drawer(),
            Panel::Jobs => self.jobs_view(),
        };

        let panel_view = opaque(container(content).padding(8. * s).style(move |_| {
            container::Style {
                background: Some(self.tokens.ui.bg_panel.to_iced().into()),
                border: iced::Border {
                    color: self.tokens.ui.border_strong.to_iced(),
                    width: self.tokens.metrics.border_width,
                    radius: if panel == Panel::Jobs {
                        self.tokens.metrics.radius_md * s
                    } else {
                        0.
                    }
                    .into(),
                },
                ..Default::default()
            }
        }));

        let overlay = container(panel_view)
            .align_right(Fill)
            .align_bottom(Fill)
            .padding(
                iced::Padding::default()
                    .bottom(22. * s)
                    .right(if panel == Panel::Jobs { 8. * s } else { 0. }),
            );

        if panel == Panel::Jobs {
            stack![
                editor,
                container(mouse_area(space().width(Fill).height(Fill)).on_press(Message::CloseHud))
                    .padding(iced::Padding::default().bottom(22. * s)),
                overlay
            ]
            .into()
        } else {
            stack![editor, overlay].into()
        }
    }

    fn hud_rule(&self) -> Element<'_, Message> {
        container(space().width(Fill).height(self.tokens.metrics.border_width))
            .style(|_| container::Style {
                background: Some(self.tokens.ui.border_subtle.to_iced().into()),
                ..Default::default()
            })
            .into()
    }

    fn jobs_view(&self) -> Element<'_, Message> {
        let s = self.tokens.ui_scale;

        let jobs = self.hud.jobs.rows();

        let mut list = column![
            row![
                self.label("Background Jobs")
                    .color(self.tokens.ui.text_primary.to_iced()),
                space::horizontal(),
                self.hud_button("Clear finished", Message::ClearFinished)
            ]
            .align_y(iced::Center)
        ]
        .spacing(8. * s);

        if jobs.is_empty() {
            list = list.push(self.mono("No background jobs"))
        }

        for job in jobs {
            list = list.push(self.hud_rule()).push(self.job_row(&job));
        }
        container(
            scrollable(
                list.width(Fill)
                    .padding(iced::Padding::default().right(10. * s)),
            )
            .style(|theme, status| style::thin_scrollbar(&self.tokens, theme, status)),
        )
        .width(324. * s)
        .max_height(304. * s)
        .into()
    }

    fn job_row(&self, job: &crate::jobs::BackgroundJob) -> Element<'_, Message> {
        let s = self.tokens.ui_scale;
        let kind = match job.kind {
            JobKind::Peaks => "Peaks",
            JobKind::Thumbnails => "Thumbnails",
            JobKind::Proxy => "Proxy",
            JobKind::AudioConform => "Audio Conform",
            JobKind::CodecProbes => "Codec Probes",
            JobKind::CacheScan => "Cache Scan",
            JobKind::StillExport => "Still Export",
            JobKind::Export => "Export",
        };

        let title = row![
            self.label(kind).color(self.tokens.ui.accent.to_iced()),
            container(self.label(job.title.clone()).wrapping(text::Wrapping::None))
                .clip(true)
                .width(Fill)
        ]
        .spacing(6. * s)
        .align_y(iced::Center);

        let title: Element<'_, Message> = if job.kind == JobKind::Export {
            button(container(title).width(Fill).align_y(iced::Center))
                .padding(0)
                .width(Fill)
                .style(|_, status| style::button_ghost(&self.tokens, status))
                .on_press(Message::Action(crate::app::Action::Export))
                .into()
        } else {
            title.into()
        };
        let mut line = row![title].spacing(6. * s).align_y(iced::Center);

        if job.active() && job.cancellable {
            line = line.push(self.hud_button("Cancel", Message::CancelJob(job.id)))
        }

        let ui = &self.tokens.ui;

        let (status, color) = match &job.status {
            JobStatus::Completed => ("Completed", ui.success),
            JobStatus::Cancelled => ("Cancelled", ui.text_muted),
            JobStatus::Queued => ("Queued", ui.text_muted),
            JobStatus::Running => ("Running", ui.accent),
            JobStatus::Failed(_) => ("Failed", ui.danger),
        };

        let badge = container(self.label(status).color(color.to_iced()))
            .padding([2. * s, 5. * s])
            .style(move |_| container::Style {
                background: Some(color.to_iced().scale_alpha(0.10).into()),
                ..Default::default()
            });

        let mut detail = row![badge].spacing(6. * s);

        if let JobStatus::Failed(e) = &job.status {
            detail = detail.push(self.label(e).color(ui.danger.to_iced()))
        } else if job.active() {
            if let Some(stage) = &job.stage {
                detail = detail.push(self.label(stage))
            }

            if let Some(v) = job.progress {
                detail = detail.push(self.mono(format!("{:.0}%", 100. * v)))
            }
        }

        let mut list = column![line, detail].spacing(5. * s);

        if job.active() {
            let track = |v| {
                iced::widget::progress_bar(0.0..=1., v)
                    .girth(3. * s)
                    .style(|_| iced::widget::progress_bar::Style {
                        background: self.tokens.ui.border_subtle.to_iced().into(),
                        bar: self.tokens.ui.accent.to_iced().into(),
                        border: Default::default(),
                    })
            };
            list = if let Some(value) = job.progress {
                list.push(track(value))
            } else {
                let step = ((job.created_at.elapsed().as_millis() / 333) % 12) as u16;
                let left = step.abs_diff(6) + 1;
                list.push(row![
                    track(0.).length(iced::Length::FillPortion(left)),
                    track(1.).length(iced::Length::FillPortion(3)),
                    track(0.).length(iced::Length::FillPortion(8 - left))
                ])
            }
        }

        list.into()
    }
}

fn bytes(n: u64) -> String {
    if n >= 1 << 30 {
        format!("{:.1}G", n as f64 / 1073741824.)
    } else if n >= 1 << 20 {
        format!("{:.1}M", n as f64 / 1048576.)
    } else if n >= 1024 {
        format!("{}K", n / 1024)
    } else {
        format!("{n}B")
    }
}
