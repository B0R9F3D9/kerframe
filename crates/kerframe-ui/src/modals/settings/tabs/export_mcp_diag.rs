use super::{
    Alignment, F, Fill, M, Page, action, choices, input, path, reset, row, segments, text, toggle,
    unit,
};
use kerframe_core::export::{EncoderSpeed as Speed, ExportPreset as Preset};
use kerframe_core::settings::McpTransport as Transport;
use kerframe_session::control::McpBridgeStatus as Status;

pub(crate) fn export(p: &mut Page<'_>) {
    let (a, t) = (p.a, p.t);
    let x = &a.draft.export_defaults;
    let d = p.defaults.export_defaults.clone();

    p.group("Defaults");
    p.row(
        "Default preset",
        "Start each export with these settings.",
        "youtube discord master",
        reset(x.default_preset, d.default_preset, M::SetDefaultPreset),
        choices(
            t,
            vec![
                ("YouTube 1080p60", Preset::YouTube1080p60),
                ("YouTube 4K60", Preset::YouTube4k60),
                ("Discord 10 MB", Preset::Discord10Mb),
                ("Master 10-bit", Preset::Master10Bit),
                ("AV1 CPU 10-bit", Preset::Av1Cpu10Bit),
            ],
            x.default_preset,
            M::SetDefaultPreset,
        ),
    );
    p.field(
        "Output directory",
        "Choose where to save exported files.",
        "folder path",
        F::ExportOutputDir,
        path(
            a,
            t,
            F::ExportOutputDir,
            "Project folder",
            M::BrowseExportOutputDir,
        ),
    );
    p.field(
        "Target loudness",
        "Leave empty to skip loudness normalization.",
        "audio lufs",
        F::ExportTargetLufs,
        unit(a, t, F::ExportTargetLufs, "LUFS"),
    );
    p.row(
        "Fast start (progressive MP4)",
        "Allow playback before the download finishes.",
        "streaming",
        reset(
            x.progressive_download,
            d.progressive_download,
            M::SetProgressiveDownload,
        ),
        toggle(t, x.progressive_download, M::SetProgressiveDownload),
    );
    p.row(
        "Encoder speed",
        "Prioritize speed or visual quality.",
        "",
        reset(x.encoder_speed, d.encoder_speed, M::SetExportEncoderSpeed),
        segments(
            t,
            [("Fast", Speed::Fast), ("Quality", Speed::Quality)],
            x.encoder_speed,
            M::SetExportEncoderSpeed,
        ),
    );

    p.group("Custom Templates");
    p.row(
        "Saved presets",
        if a.export_templates.is_empty() {
            "No custom templates saved yet."
        } else {
            ""
        },
        "reload",
        None,
        action(t, "Reload", Some(M::ReloadExportTemplates), false),
    );
    for item in &a.export_templates {
        if p.matches(&item.name, "", "preset") {
            p.push(
                row![
                    text(&item.name).width(Fill).size(13. * t.ui_scale),
                    super::super::widgets::clear_button(
                        t,
                        M::DeleteExportTemplate(item.path.clone())
                    )
                ]
                .align_y(Alignment::Center)
                .into(),
            );
        }
    }
}

pub(crate) fn mcp(p: &mut Page<'_>) {
    let (a, t) = (p.a, p.t);
    let x = &a.draft.mcp;
    let d = p.defaults.mcp.clone();
    let status = &a.mcp.status;
    let (state, color) = match status {
        Status::Disabled => ("Disabled", t.ui.text_muted),
        Status::Starting => ("Starting…", t.ui.text_muted),
        Status::Error(_) => ("Error", t.ui.danger),
        Status::Socket(_) | Status::Loopback { .. } => ("Running", t.ui.success),
    };

    p.group("Bridge Server");
    p.row(
        "Enable MCP bridge",
        "Allow local agents to connect to Kerframe.",
        "server",
        reset(x.enabled, d.enabled, M::ToggleMcpEnabled),
        row![
            text(state).size(12. * t.ui_scale).color(color.to_iced()),
            toggle(t, x.enabled, M::ToggleMcpEnabled)
        ]
        .spacing(8. * t.ui_scale)
        .align_y(Alignment::Center)
        .into(),
    );
    p.row(
        "Transport",
        "Choose how local clients connect.",
        "tcp",
        reset(x.transport, d.transport, M::SetMcpTransport),
        segments(
            t,
            [
                ("Local Socket", Transport::Socket),
                ("Loopback TCP", Transport::LoopbackTcp),
            ],
            x.transport,
            M::SetMcpTransport,
        ),
    );
    if x.transport == Transport::LoopbackTcp {
        p.field(
            "Loopback port",
            "Use this TCP port for local connections.",
            "network",
            F::McpLoopbackPort,
            input(a, t, F::McpLoopbackPort, "", 100.),
        );
    }

    p.group("Client Setup");
    if p.matches("Client config", "Endpoint", "config json cursor claude") {
        p.note(&status.description());
    }
    if status.token().is_some() {
        p.row(
            "Session token",
            "Copy credentials only to trusted clients.",
            "bearer",
            None,
            action(t, "Copy Bearer Token", Some(M::CopyMcpToken), false),
        );
    }
    p.row(
        "Client config",
        "Connect Claude Code or Cursor to this editor session.",
        "config json cursor claude",
        None,
        action(
            t,
            "Copy MCP Client Config (JSON)",
            matches!(status, Status::Socket(_) | Status::Loopback { .. })
                .then_some(M::CopyMcpSnippet),
            false,
        ),
    );

    p.group("Recent Commands");
    if p.matches("Recent commands", "", "tools") {
        if a.mcp.recent.is_empty() {
            p.note("No recent commands to show.");
        }
        for line in &a.mcp.recent {
            p.note(line);
        }
    }
}

pub(crate) fn diagnostics(p: &mut Page<'_>) {
    let (a, t) = (p.a, p.t);

    p.group("System Summary");
    if p.matches(
        "System summary",
        "GPU audio CPU RAM FFmpeg OS version",
        "copy",
    ) {
        let s = t.ui_scale;
        let mut table = iced::widget::Column::new().spacing(8. * s).width(Fill);
        for line in a
            .diagnostics_banner
            .as_deref()
            .unwrap_or("Loading…")
            .lines()
        {
            let (label, value) = line.split_once(": ").unwrap_or(("", line));
            table = table.push(row![
                text(label)
                    .width(78. * s)
                    .size(12. * s)
                    .color(t.ui.text_secondary.to_iced()),
                text(value).width(Fill).size(12. * s)
            ]);
        }
        p.push(
            iced::widget::container(
                row![
                    table,
                    action(t, "Copy Summary", Some(M::CopySummary), false)
                ]
                .spacing(12. * s),
            )
            .padding(12. * s)
            .style(|_| kerframe_design::style::card_surface(t))
            .into(),
        );
    }

    p.group("Support & Logs");
    p.row(
        "Logs folder",
        "Inspect recent application logs.",
        "",
        None,
        action(t, "Open Folder", Some(M::RevealLogs), false),
    );
    p.row(
        "Diagnostic bundle",
        "Save system details and logs for support.",
        "zip",
        None,
        action(t, "Export .zip…", Some(M::ExportDiagnosticBundle), false),
    );
    p.row(
        "Performance benchmark",
        "Available in v1.1.",
        "",
        None,
        action(t, "Run Benchmark", None, false),
    );
}
