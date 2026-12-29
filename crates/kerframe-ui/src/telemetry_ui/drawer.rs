use super::{
    App, Arc, Element, Fill, HudSparklineSource, Message, bytes, container, convert_ring, row,
    scrollable, text,
};
use iced::widget::{column, space};
use kerframe_core::{ActiveRenderPath, ZeroCopyPolicy};
use kerframe_design::theme::HexColor;
use kerframe_design::widgets::sparkline::{self, SparklineSample};

impl App {
    pub(super) fn drawer<'a>(&'a self) -> Element<'a, Message> {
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
                    .style(|theme, status| {
                        kerframe_design::style::thin_scrollbar(&self.tokens, theme, status)
                    })
                    .into()
            };

            container(content)
                .padding(10. * s)
                .width(Fill)
                .style(|_| kerframe_design::style::card_surface(&self.tokens))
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
            ..kerframe_design::style::card_surface(&self.tokens)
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

pub(super) fn limit(n: u64) -> String {
    if n == 0 { "Auto".into() } else { bytes(n) }
}

pub(super) fn hit(h: u64, m: u64) -> String {
    if h == 0 && m == 0 {
        "—".into()
    } else {
        format!("{:.0}%", 100. * h as f64 / (h as f64 + m as f64))
    }
}
