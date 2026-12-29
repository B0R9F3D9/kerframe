use crate::app::App;
use crate::jobs::{JobKind, JobStatus};
use crate::panes::telemetry::{HudSparklineSource, Panel, Paused, bytes, convert_ring};
use crate::protocol::Message;
use iced::widget::{
    button, column, container, mouse_area, opaque, row, scrollable, space, stack, text, tooltip,
};
use iced::{Alignment, Element, Fill, Length, Subscription, Task};
use kerframe_core::{ActiveRenderPath, ZeroCopyPath, ZeroCopyPolicy};
use kerframe_design::fonts;
use kerframe_design::style;
use kerframe_design::theme::HexColor;
use kerframe_design::widgets::elided::{self, ElidedText};
use kerframe_design::widgets::sparkline::{self, SparklineSample};
use kerframe_session::control::McpBridgeStatus as Mcp;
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

    pub(crate) fn mono<'a>(&self, v: impl Into<String>) -> iced::widget::Text<'a> {
        text(v.into())
            .font(fonts::GEIST_MONO)
            .size(style::FONT_HUD * self.tokens.ui_scale)
            .color(self.tokens.ui.text_secondary.to_iced())
    }

    pub(crate) fn hud_button(&self, label: &str, msg: Message) -> Element<'_, Message> {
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

    pub(crate) fn hud_rule(&self) -> Element<'_, Message> {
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
                    track(0.).length(Length::FillPortion(left)),
                    track(1.).length(Length::FillPortion(3)),
                    track(0.).length(Length::FillPortion(8 - left))
                ])
            }
        }

        list.into()
    }
}

impl App {
    pub(crate) fn drawer<'a>(&'a self) -> Element<'a, Message> {
        let s = self.tokens.ui_scale;
        let t = &self.hud.snapshot;
        let r = convert_ring(&t.frame.ring);

        let budget = t.frame.budget_us.unwrap_or(1e6 / 60.);

        let (p95, peak, max) = sparkline::stats(&r, budget);
        let last = r.samples[(r.head as usize + 119) % 120];

        let heading = row![
            self.label("Telemetry")
                .color(self.tokens.ui.text_primary.to_iced()),
            container(
                self.mono(format!(
                    "Last: {:.1} ms · p95: {:.1} ms · Peak: {:.1} ms · Budget: {:.2} ms",
                    last.total() / 1000.,
                    p95 / 1000.,
                    peak / 1000.,
                    budget / 1000.
                ))
                .wrapping(text::Wrapping::None)
            )
            .width(Fill)
            .clip(true),
            self.hud_button("Purge RAM/VRAM Cache", Message::PurgeMemory),
            self.hud_button("×", Message::CloseHud)
        ]
        .align_y(iced::Center)
        .spacing(10. * s);

        let narrow = self.viewport_size.width < 1140. * s;
        let height = 257. * s;

        let card = |content: iced::widget::Column<'a, Message>| {
            let content: Element<'_, Message> = if narrow {
                content.into()
            } else {
                scrollable(content)
                    .height(Fill)
                    .style(|theme, status| style::thin_scrollbar(&self.tokens, theme, status))
                    .into()
            };

            container(content)
                .padding(10. * s)
                .width(Fill)
                .style(|_| style::card_surface(&self.tokens))
        };

        let chart = card(self.frame_chart(last, budget, max));
        let details = card(self.pipeline_card());
        let caches = card(self.resources());

        let body: Element<'_, Message> = if narrow {
            scrollable(column![chart, details, caches].spacing(8. * s))
                .height(height)
                .into()
        } else {
            row![chart, details, caches]
                .spacing(8. * s)
                .height(height)
                .into()
        };

        column![heading, body].spacing(8. * s).width(Fill).into()
    }

    fn frame_chart(
        &self,
        last: SparklineSample,
        budget: f32,
        max: f32,
    ) -> iced::widget::Column<'_, Message> {
        let s = self.tokens.ui_scale;

        let ui = &self.tokens.ui;

        let title = |name: &str| self.label(name).color(ui.text_primary.to_iced());

        let n = &self.tokens.nle;

        let colors = [
            n.track_color_blue,
            n.track_color_teal,
            n.track_color_purple,
            n.track_color_orange,
            n.track_color_green,
            ui.warning,
            ui.danger,
            ui.border_subtle,
        ]
        .map(HexColor::to_iced);

        let mut legend = row![].spacing(8. * s);

        for ((stage, color), us) in ["Decode", "Upload", "Composite", "Output", "UI"]
            .iter()
            .zip(colors)
            .zip(last.stages())
        {
            legend = legend.push(
                column![
                    self.label(format!("● {stage}")).color(color),
                    self.mono(format!("{:.2}", us / 1000.))
                ]
                .spacing(2. * s)
                .width(Fill),
            )
        }

        let plot = container(
            iced::widget::shader(sparkline::Chart {
                source: Arc::new(HudSparklineSource(Arc::clone(&self.hud.store))),
                colors,
                budget,
            })
            .width(Fill)
            .height(112. * s),
        )
        .padding(6. * s)
        .style(|_| container::Style {
            background: Some(ui.bg_base.to_iced().into()),
            ..style::card_surface(&self.tokens)
        });

        column![
            row![
                title("Frame Time · 120 frames"),
                space::horizontal(),
                self.label("CPU submit")
            ],
            legend,
            plot,
            row![
                self.mono("0 ms"),
                space::horizontal(),
                self.mono(format!("Budget {:.2} ms", budget / 1000.)),
                space::horizontal(),
                self.mono(format!("Scale {:.1} ms", max / 1000.))
            ]
        ]
        .spacing(8. * s)
    }

    fn pipeline_card(&self) -> iced::widget::Column<'_, Message> {
        let s = self.tokens.ui_scale;
        let t = &self.hud.snapshot;

        let n = &self.tokens.nle;

        let ui = &self.tokens.ui;

        let title = |name: &str| self.label(name).color(ui.text_primary.to_iced());
        let g = &t.gpu;
        let a = &t.audio;
        let path = match t.frame.active_render_path {
            ActiveRenderPath::None => "—",
            ActiveRenderPath::Raster => "Raster",
            ActiveRenderPath::OneLayerFastPath => "Fast Path",
        };

        let policy = match g.zero_copy_policy {
            ZeroCopyPolicy::Auto => "Auto",
            ZeroCopyPolicy::ForceZeroCopy => "Force Zero-Copy",
            ZeroCopyPolicy::ForceRamStaging => "Force RAM",
        };

        let pair =
            |key: &str, val: String| row![self.label(key), space::horizontal(), self.mono(val)];

        let mut details = column![
            title("Pipeline"),
            self.label(format!("{} · {}", g.adapter_name, g.backend)),
            self.label(format!(
                "Decode → {} → {path} → Output {}",
                self.path_name(),
                g.active_output_tier
                    .map_or_else(String::new, |v| format!("Tier {v}"))
            )),
            pair("Policy", policy.into())
        ]
        .spacing(5. * s);

        if let Some(reason) = &g.fallback_reason {
            details = details.push(
                container(self.label(reason).color(ui.warning.to_iced()))
                    .padding([2. * s, 5. * s])
                    .style(|_| container::Style {
                        background: Some(ui.warning.to_iced().scale_alpha(0.09).into()),
                        ..Default::default()
                    }),
            )
        }

        column![
            details,
            self.hud_rule(),
            title("Audio & Playback"),
            row![
                pair("Dropped", t.frame.dropped_frames.to_string()).width(Fill),
                pair("Underruns", a.underruns.to_string()).width(Fill)
            ]
            .spacing(22. * s),
            row![
                self.label("Output Ring"),
                self.mono(format!("{:.1}%", a.rtrb_fill_permille as f32 / 10.)),
                iced::widget::progress_bar(0.0..=1000., a.rtrb_fill_permille as f32)
                    .length(80. * s)
                    .girth(4. * s)
                    .style(|_| iced::widget::progress_bar::Style {
                        background: ui.border_subtle.to_iced().into(),
                        bar: n.track_color_green.to_iced().into(),
                        border: Default::default()
                    }),
                space::horizontal(),
                self.label("Latency"),
                self.mono(format!("{:.1} ms", a.output_latency_ms))
            ]
            .spacing(6. * s)
            .align_y(iced::Center),
            self.label(if a.device_rate_hz == 0 {
                "Audio: off".into()
            } else {
                format!(
                    "{} · {} · {} kHz",
                    a.device_name,
                    a.host,
                    a.device_rate_hz as f32 / 1000.
                )
            })
        ]
        .spacing(7. * s)
    }

    fn resources(&self) -> iced::widget::Column<'_, Message> {
        let t = &self.hud.snapshot;
        let b = &t.broker;
        let s = self.tokens.ui_scale;
        let c = &t.caches;

        let leases = |v, l| {
            if l == 0 {
                "—".into()
            } else {
                format!("{v}/{l}")
            }
        };
        let vram = if b.vram_limit_bytes == 0 {
            "Auto".into()
        } else {
            format!("{}/{}", bytes(b.vram_used_bytes), bytes(b.vram_limit_bytes))
        };

        let line = |name: &str, used: String, limit: String, hit: String| {
            row![
                self.label(name).width(Fill),
                self.mono(used).width(58. * s).align_x(iced::Right),
                self.mono(limit).width(58. * s).align_x(iced::Right),
                self.mono(hit).width(46. * s).align_x(iced::Right)
            ]
        };

        let mut table = column![
            self.label("Resources & Caches")
                .color(self.tokens.ui.text_primary.to_iced()),
            self.label(format!(
                "HW Dec {} · HW Enc {} · IO {:.0}% · VRAM {vram}",
                leases(b.hw_decode_active, b.hw_decode_limit),
                leases(b.hw_encode_active, b.hw_encode_limit),
                b.io_budget_used_permille as f32 / 10.
            )),
            self.hud_rule(),
            line("Cache", "Used".into(), "Limit".into(), "Hit".into())
        ]
        .spacing(6. * s);

        for (name, v) in [("L1", &c.l1), ("L2", &c.l2), ("L3", &c.l3.usage)] {
            table = table.push(line(
                name,
                bytes(v.used_bytes),
                limit(v.limit_bytes),
                hit(v.hits, v.misses),
            ))
        }
        let d = &c.l3.categories;

        for (name, v) in [
            ("Audio Conform", &d.audio_conform),
            ("Proxies", &d.proxies),
            ("Thumbnails", &d.thumbnails),
            ("Render Cache", &d.render_cache),
        ] {
            table = table.push(line(
                name,
                bytes(v.used_bytes),
                limit(v.quota_bytes),
                hit(v.hits, v.misses),
            ))
        }

        table
    }
}

pub(crate) fn limit(n: u64) -> String {
    if n == 0 { "Auto".into() } else { bytes(n) }
}

pub(crate) fn hit(h: u64, m: u64) -> String {
    if h == 0 && m == 0 {
        "—".into()
    } else {
        format!("{:.0}%", 100. * h as f64 / (h as f64 + m as f64))
    }
}

impl App {
    pub(crate) fn preview_failure(&self) -> Option<String> {
        if let Some(error) = self
            .preview_error
            .as_ref()
            .filter(|error| !error.is_empty())
        {
            return Some(error.clone());
        }
        self.preview
            .as_ref()
            .and_then(|preview| preview.current_error())
            .filter(|error| !error.is_empty())
    }

    pub(crate) fn status_line(&self) -> Option<(String, bool)> {
        if let Some(error) = self.preview_failure() {
            return Some((error, true));
        }
        let status = self.transport.status_text();
        (!status.is_empty()).then_some((status, false))
    }

    pub(crate) fn status_widget<'a>(&'a self, scale: f32) -> Element<'a, Message> {
        let Some((label, is_error)) = self.status_line() else {
            return space::horizontal().into();
        };

        if !is_error
            && (label == "Audio: ready"
                || (self.hud.snapshot.audio.device_rate_hz > 0
                    && label.starts_with("Audio: ")
                    && label.ends_with("kHz")))
        {
            return space::horizontal().into();
        }
        let color = if is_error {
            self.tokens.ui.danger.to_iced()
        } else {
            self.tokens.ui.text_secondary.to_iced()
        };
        container(
            ElidedText::new(label, style::FONT_HUD * scale, fonts::GEIST_MONO, color).with_tooltip(
                elided::TooltipConfig::new(
                    fonts::GEIST_MONO,
                    style::FONT_HUD * scale,
                    self.tokens.ui.text_primary.to_iced(),
                    style::tooltip_box(&self.tokens),
                    4.0 * scale,
                    4.0 * scale,
                ),
            ),
        )
        .width(Fill)
        .height(Length::Fixed(style::COMPACT_HEIGHT * scale))
        .align_y(Alignment::Center)
        .into()
    }

    pub(crate) fn label<'a>(&self, v: impl Into<String>) -> iced::widget::Text<'a> {
        text(v.into())
            .font(fonts::GEIST)
            .size(style::FONT_CONTROL * self.tokens.ui_scale)
            .color(self.tokens.ui.text_secondary.to_iced())
    }

    pub(crate) fn path_name(&self) -> &'static str {
        match self.hud.snapshot.gpu.zero_copy_path {
            ZeroCopyPath::ZeroCopy => "Zero-Copy",
            ZeroCopyPath::RamStaging => "RAM Staging",
            ZeroCopyPath::Unknown => "—",
        }
    }

    pub(crate) fn status_bar(&self) -> Element<'_, Message> {
        let s = self.tokens.ui_scale;
        let w = self.viewport_size.width / s;
        let mut bar = row![].align_y(iced::Center).spacing(10. * s);
        for item in self.status_bar_canvas_items(w, s) {
            bar = bar.push(item);
        }
        for item in self.status_bar_primary_items(s) {
            bar = bar.push(item);
        }
        for item in self.status_bar_gpu_items(w, s) {
            bar = bar.push(item);
        }
        for item in self.status_bar_cache_items(w, s) {
            bar = bar.push(item);
        }
        for item in self.status_bar_audio_items(w, s) {
            bar = bar.push(item);
        }
        let mcp = self.status_bar_mcp_button(s);
        let info = self.status_bar_info_button(bar, s);
        let jobs = self.status_bar_jobs_button(s);
        container(row![info, mcp, jobs].align_y(iced::Center))
            .width(Fill)
            .center_y(22. * s)
            .clip(true)
            .style(|_| style::panel_container(&self.tokens))
            .into()
    }

    fn status_bar_divider<'a>(&'a self, s: f32) -> Element<'a, Message> {
        let ui = &self.tokens.ui;
        container(
            space()
                .width(self.tokens.metrics.border_width)
                .height(13. * s),
        )
        .style(|_| container::Style {
            background: Some(ui.border_subtle.to_iced().into()),
            ..Default::default()
        })
        .into()
    }

    fn status_bar_canvas_items<'a>(&'a self, w: f32, s: f32) -> Vec<Element<'a, Message>> {
        if w <= 580. {
            return Vec::new();
        }
        let c = &self.snapshot.project().canvas;
        vec![
            self.mono(format!(
                "{}×{} · {} fps",
                c.width,
                c.height,
                crate::format::fps(c.fps)
            ))
            .into(),
            self.status_bar_divider(s),
        ]
    }

    fn status_bar_primary_items<'a>(&'a self, s: f32) -> Vec<Element<'a, Message>> {
        let ui = &self.tokens.ui;
        let t = &self.hud.snapshot;
        let ring = &t.frame.ring;
        let x = ring.samples[(ring.head as usize + 119) % 120];
        let budget = t.frame.budget_us.unwrap_or(1e6 / 60.);
        let health = if self.preview_failure().is_some() {
            ui.danger
        } else if ring.len == 0 {
            ui.text_muted
        } else if x.total() <= budget && !self.hud.recent_drop {
            ui.success
        } else if x.total() <= budget * 1.5 {
            ui.warning
        } else {
            ui.danger
        };
        let req = self.preview_controller.current_request();
        let (pw, ph) = req.render_dimensions();
        vec![
            self.label(format!(
                "Preview 1/{} ({pw}×{ph})",
                req.effective_scale().factor().recip() as u32
            ))
            .into(),
            self.status_bar_divider(s),
            row![
                self.label("●").color(health.to_iced()),
                self.mono(if ring.len == 0 {
                    "— ms".into()
                } else {
                    format!("{:.1} ms", x.total() / 1000.)
                })
            ]
            .spacing(5. * s)
            .align_y(iced::Center)
            .into(),
            self.status_widget(s),
        ]
    }

    fn status_bar_gpu_items<'a>(&'a self, w: f32, s: f32) -> Vec<Element<'a, Message>> {
        let g = &self.hud.snapshot.gpu;
        if w <= 1220. || g.adapter_name.is_empty() {
            return Vec::new();
        }
        let name = g.adapter_name.trim_start_matches("NVIDIA GeForce ");
        vec![
            self.label(format!(
                "{} · {}",
                name.chars().take(26).collect::<String>(),
                g.backend
            ))
            .into(),
            self.status_bar_divider(s),
        ]
    }

    fn status_bar_cache_items<'a>(&'a self, w: f32, s: f32) -> Vec<Element<'a, Message>> {
        if w <= 1020. {
            return Vec::new();
        }
        let t = &self.hud.snapshot;
        vec![
            self.mono(format!(
                "L2 {} · L3 {}",
                bytes(t.caches.l2.used_bytes),
                bytes(t.caches.l3.usage.used_bytes)
            ))
            .into(),
            self.status_bar_divider(s),
        ]
    }

    fn status_bar_audio_items<'a>(&'a self, w: f32, s: f32) -> Vec<Element<'a, Message>> {
        if w <= 810. {
            return Vec::new();
        }
        let a = &self.hud.snapshot.audio;
        vec![
            self.label(if a.device_rate_hz == 0 {
                "Audio: off".into()
            } else {
                format!("{} kHz {}", a.device_rate_hz as f32 / 1000., a.host)
            })
            .into(),
            self.status_bar_divider(s),
        ]
    }

    fn status_bar_mcp_button<'a>(&'a self, s: f32) -> Element<'a, Message> {
        let ui = &self.tokens.ui;
        let (label, color) = match &self.mcp.status {
            Mcp::Disabled => ("MCP off".to_owned(), ui.text_muted),
            Mcp::Starting => ("MCP …".to_owned(), ui.text_muted),
            Mcp::Error(_) => ("MCP err".to_owned(), ui.danger),
            Mcp::Socket(_) => ("MCP ipc ●".to_owned(), ui.success),
            Mcp::Loopback { endpoint, .. } => (
                format!("MCP :{} ●", endpoint.rsplit(':').next().unwrap_or_default()),
                ui.success,
            ),
        };
        tooltip(
            button(self.label(label).color(color.to_iced()))
                .padding([0., 8. * s])
                .style(|_, st| style::button_ghost(&self.tokens, st))
                .on_press(Message::OpenMcp),
            self.label(self.mcp.status.description()),
            tooltip::Position::Top,
        )
        .style(|_| style::tooltip_box(&self.tokens))
        .into()
    }

    fn status_bar_info_button<'a>(
        &'a self,
        bar: iced::widget::Row<'a, Message>,
        s: f32,
    ) -> Element<'a, Message> {
        let x = self.hud.snapshot.frame.ring.samples
            [(self.hud.snapshot.frame.ring.head as usize + 119) % 120];
        let hint = self.telemetry_hint(x);
        tooltip(
            button(container(bar).center_y(22. * s).width(Fill).clip(true))
                .padding([0., 8. * s])
                .width(Fill)
                .style(|_, st| style::button_ghost(&self.tokens, st))
                .on_press(Message::ToggleTelemetry),
            self.label(hint),
            tooltip::Position::Top,
        )
        .style(|_| style::tooltip_box(&self.tokens))
        .into()
    }

    fn status_bar_jobs_button<'a>(&'a self, s: f32) -> Element<'a, Message> {
        let ui = &self.tokens.ui;
        let n = self.hud.jobs.active_count();
        button(
            self.label(format!("{}Jobs: {n} ▾", if n > 0 { "● " } else { "" }))
                .color(if n > 0 { ui.accent } else { ui.text_muted }.to_iced()),
        )
        .padding([0., 8. * s])
        .style(|_, st| style::button_ghost(&self.tokens, st))
        .on_press(Message::ToggleJobs)
        .into()
    }

    fn telemetry_hint(&self, x: kerframe_core::FrameTimingSample) -> String {
        let g = &self.hud.snapshot.gpu;

        let chord = crate::modals::settings::tabs::keymaps::effective_chord(
            &self.settings,
            "telemetry_drawer",
        )
        .unwrap_or_default();
        let [d, u, m, o, v] = x.stages().map(|n| n / 1000.);
        format!(
            "Telemetry Drawer ({chord})\n{} · {} · {}\nDecode {d:.2} / Upload {u:.2} / Composite {m:.2} / Output {o:.2} / UI {v:.2} ms",
            g.adapter_name,
            g.backend,
            self.path_name()
        )
    }
}
