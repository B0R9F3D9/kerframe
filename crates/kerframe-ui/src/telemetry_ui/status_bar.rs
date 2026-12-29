use super::{App, Element, Fill, Message, button, bytes, container, row, style, text};
use crate::{
    app::{ElidedText, elided},
    fonts,
};
use iced::{Alignment, Length, widget::space};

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

    pub(super) fn label<'a>(&self, v: impl Into<String>) -> iced::widget::Text<'a> {
        text(v.into())
            .font(fonts::GEIST)
            .size(style::FONT_CONTROL * self.tokens.ui_scale)
            .color(self.tokens.ui.text_secondary.to_iced())
    }

    pub(super) fn path_name(&self) -> &'static str {
        use kerframe_core::ZeroCopyPath;
        match self.hud.snapshot.gpu.zero_copy_path {
            ZeroCopyPath::ZeroCopy => "Zero-Copy",
            ZeroCopyPath::RamStaging => "RAM Staging",
            ZeroCopyPath::Unknown => "—",
        }
    }

    pub(crate) fn status_bar(&self) -> Element<'_, Message> {
        use iced::widget::tooltip;
        let s = self.tokens.ui_scale;
        let w = self.viewport_size.width / s;

        let ui = &self.tokens.ui;
        let t = &self.hud.snapshot;
        let g = &t.gpu;
        let a = &t.audio;
        let c = &self.snapshot.project().canvas;
        let req = self.preview_controller.current_request();
        let (pw, ph) = req.render_dimensions();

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

        let divider = || {
            container(
                space()
                    .width(self.tokens.metrics.border_width)
                    .height(13. * s),
            )
            .style(|_| container::Style {
                background: Some(ui.border_subtle.to_iced().into()),
                ..Default::default()
            })
        };
        let dot = |color: crate::theme::HexColor| self.label("●").color(color.to_iced());

        let mut bar = row![].align_y(iced::Center).spacing(10. * s);

        if w > 580. {
            bar = bar
                .push(self.mono(format!(
                    "{}×{} · {} fps",
                    c.width,
                    c.height,
                    crate::format::fps(c.fps)
                )))
                .push(divider())
        }

        bar = bar
            .push(self.label(format!(
                "Preview 1/{} ({pw}×{ph})",
                req.effective_scale().factor().recip() as u32
            )))
            .push(divider())
            .push(
                row![
                    dot(health),
                    self.mono(if ring.len == 0 {
                        "— ms".into()
                    } else {
                        format!("{:.1} ms", x.total() / 1000.)
                    })
                ]
                .spacing(5. * s)
                .align_y(iced::Center),
            )
            .push(self.status_widget(s));

        if w > 1220. && !g.adapter_name.is_empty() {
            let name = g.adapter_name.trim_start_matches("NVIDIA GeForce ");

            bar = bar
                .push(self.label(format!(
                    "{} · {}",
                    name.chars().take(26).collect::<String>(),
                    g.backend
                )))
                .push(divider())
        }

        if w > 1020. {
            bar = bar
                .push(self.mono(format!(
                    "L2 {} · L3 {}",
                    bytes(t.caches.l2.used_bytes),
                    bytes(t.caches.l3.usage.used_bytes)
                )))
                .push(divider())
        }

        if w > 810. {
            bar = bar
                .push(self.label(if a.device_rate_hz == 0 {
                    "Audio: off".into()
                } else {
                    format!("{} kHz {}", a.device_rate_hz as f32 / 1000., a.host)
                }))
                .push(divider())
        }

        use crate::mcp_bridge::McpBridgeStatus as Mcp;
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
        let mcp = tooltip(
            button(self.label(label).color(color.to_iced()))
                .padding([0., 8. * s])
                .style(|_, st| style::button_ghost(&self.tokens, st))
                .on_press(Message::OpenMcp),
            self.label(self.mcp.status.description()),
            tooltip::Position::Top,
        )
        .style(|_| style::tooltip_box(&self.tokens));
        let hint = self.telemetry_hint(x);

        let info = tooltip(
            button(container(bar).center_y(22. * s).width(Fill).clip(true))
                .padding([0., 8. * s])
                .width(Fill)
                .style(|_, st| style::button_ghost(&self.tokens, st))
                .on_press(Message::ToggleTelemetry),
            self.label(hint),
            tooltip::Position::Top,
        )
        .style(|_| style::tooltip_box(&self.tokens));

        let n = self.hud.jobs.active_count();

        let jobs = button(
            self.label(format!("{}Jobs: {n} ▾", if n > 0 { "● " } else { "" }))
                .color(if n > 0 { ui.accent } else { ui.text_muted }.to_iced()),
        )
        .padding([0., 8. * s])
        .style(|_, st| style::button_ghost(&self.tokens, st))
        .on_press(Message::ToggleJobs);

        container(row![info, mcp, jobs].align_y(iced::Center))
            .width(Fill)
            .center_y(22. * s)
            .clip(true)
            .style(|_| style::panel_container(&self.tokens))
            .into()
    }

    fn telemetry_hint(&self, x: kerframe_core::FrameTimingSample) -> String {
        let g = &self.hud.snapshot.gpu;

        let chord = crate::settings_modal::tabs::keymaps::effective_chord(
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
