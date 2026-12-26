//! Export Defaults, MCP & Agent and Diagnostics tabs.

use iced::Element;
use iced::widget::{Column, button, container, row, text};
use iced::{Alignment, Length};

use crate::fonts;
use crate::settings_modal::layout;
use crate::settings_modal::{SettingsField, SettingsMessage, SettingsModalState};
use crate::style;
use crate::theme::ThemeTokens;
use kerframe_core::{EncoderSpeed, ExportPreset, McpTransport};

fn action_button<'a>(
    tokens: &'a ThemeTokens,
    label: &'a str,
    message: SettingsMessage,
    primary: bool,
) -> Element<'a, SettingsMessage> {
    let s = tokens.ui_scale;
    button(
        text(label)
            .size(style::FONT_CONTROL * s)
            .font(fonts::GEIST)
            .wrapping(text::Wrapping::None),
    )
    .height(Length::Fixed(style::CONTROL_HEIGHT * s))
    .padding([0.0, 8.0 * s])
    .on_press(message)
    .style(move |_, status| {
        if primary {
            style::button_primary(tokens, status)
        } else {
            style::button_secondary(tokens, status)
        }
    })
    .into()
}

pub(super) fn export_view<'a>(
    state: &'a SettingsModalState,
    tokens: &'a ThemeTokens,
) -> Element<'a, SettingsMessage> {
    let s = tokens.ui_scale;
    let settings = &state.draft;

    let defaults = Column::new()
        .spacing(8.0 * s)
        .push(layout::row(
            tokens,
            "Default preset",
            "Applied to new export tasks; custom templates stay in export_presets/*.json.",
            layout::pick(
                tokens,
                vec![
                    "YouTube 1080p60",
                    "YouTube 4K60",
                    "Discord 10 MB",
                    "Master 10-bit",
                ],
                Some(match settings.export_defaults.default_preset {
                    ExportPreset::YouTube1080p60 => "YouTube 1080p60",
                    ExportPreset::YouTube4k60 => "YouTube 4K60",
                    ExportPreset::Discord10Mb => "Discord 10 MB",
                    ExportPreset::Master10Bit => "Master 10-bit",
                }),
                |label: &'static str| {
                    SettingsMessage::SetDefaultPreset(match label {
                        "YouTube 4K60" => ExportPreset::YouTube4k60,
                        "Discord 10 MB" => ExportPreset::Discord10Mb,
                        "Master 10-bit" => ExportPreset::Master10Bit,
                        _ => ExportPreset::YouTube1080p60,
                    })
                },
                190.0,
            ),
        ))
        .push(layout::row(
            tokens,
            "Output directory",
            "Empty uses the platform video directory; stored as export_defaults.output_dir.",
            row![
                layout::text_field(
                    state,
                    tokens,
                    SettingsField::ExportOutputDir,
                    "System video folder",
                    260.0,
                ),
                action_button(
                    tokens,
                    "Browse…",
                    SettingsMessage::BrowseExportOutputDir,
                    false,
                ),
            ]
            .spacing(6.0 * s)
            .align_y(Alignment::Start)
            .into(),
        ))
        .push(layout::row(
            tokens,
            "Target loudness (LUFS)",
            "Empty disables normalization; otherwise a finite value in [-70; 0].",
            layout::text_field(
                state,
                tokens,
                SettingsField::ExportTargetLufs,
                "-14.0",
                140.0,
            ),
        ))
        .push(layout::row(
            tokens,
            "Progressive download",
            "Place the moov atom for progressive playback when supported.",
            layout::toggle(
                tokens,
                settings.export_defaults.progressive_download,
                SettingsMessage::SetProgressiveDownload(
                    !settings.export_defaults.progressive_download,
                ),
            ),
        ))
        .push(layout::row(
            tokens,
            "Encoder speed",
            "Default speed/quality tradeoff for new exports.",
            layout::pick(
                tokens,
                vec!["Fast", "Quality"],
                Some(match settings.export_defaults.encoder_speed {
                    EncoderSpeed::Fast => "Fast",
                    EncoderSpeed::Quality => "Quality",
                }),
                |label: &'static str| {
                    SettingsMessage::SetExportEncoderSpeed(if label == "Quality" {
                        EncoderSpeed::Quality
                    } else {
                        EncoderSpeed::Fast
                    })
                },
                140.0,
            ),
        ))
        .into();

    let mut templates = Column::new().spacing(4.0 * s).width(Length::Fill);
    if state.export_templates.is_empty() {
        templates = templates.push(
            text("No custom templates found in export_presets/*.json.")
                .size(style::FONT_HUD * s)
                .font(fonts::GEIST)
                .color(tokens.ui.text_secondary.to_iced()),
        );
    }
    for template in &state.export_templates {
        templates = templates.push(
            row![
                Column::new()
                    .spacing(1.0 * s)
                    .width(Length::Fill)
                    .push(
                        text(template.name.clone())
                            .size(style::FONT_CONTROL * s)
                            .font(fonts::GEIST)
                            .color(tokens.ui.text_primary.to_iced()),
                    )
                    .push(
                        text(template.path.display().to_string())
                            .size(style::FONT_HUD * s)
                            .font(fonts::GEIST_MONO)
                            .color(tokens.ui.text_secondary.to_iced()),
                    ),
                action_button(
                    tokens,
                    "Delete",
                    SettingsMessage::DeleteExportTemplate(template.path.clone()),
                    false,
                ),
            ]
            .spacing(8.0 * s)
            .align_y(Alignment::Center)
            .width(Length::Fill),
        );
    }
    templates = templates.push(
        row![
            action_button(
                tokens,
                "Reload Templates",
                SettingsMessage::ReloadExportTemplates,
                false,
            ),
            text(state.status.clone().unwrap_or_else(|| {
                "Custom templates are read from the user config directory.".to_owned()
            }))
            .size(style::FONT_HUD * s)
            .font(fonts::GEIST)
            .color(tokens.ui.text_secondary.to_iced()),
        ]
        .spacing(8.0 * s)
        .align_y(Alignment::Center),
    );

    Column::new()
        .spacing(12.0 * s)
        .width(Length::Fill)
        .push(layout::card(
            tokens,
            "Export Defaults",
            "Applied immediately to newly configured export tasks in Phase 3.10c.",
            defaults,
        ))
        .push(layout::card(
            tokens,
            "Custom Templates",
            "export_presets/*.json files can be listed, reloaded and deleted here.",
            templates.into(),
        ))
        .into()
}

pub(super) fn mcp_view<'a>(
    state: &'a SettingsModalState,
    tokens: &'a ThemeTokens,
) -> Element<'a, SettingsMessage> {
    let s = tokens.ui_scale;
    let settings = &state.draft;
    let connection = Column::new()
        .spacing(8.0 * s)
        .push(layout::row(
            tokens,
            "Enable MCP bridge",
            "Settings persist now; the live bridge starts in Phase 5.1.",
            layout::toggle(
                tokens,
                settings.mcp.enabled,
                SettingsMessage::ToggleMcpEnabled(!settings.mcp.enabled),
            ),
        ))
        .push(layout::row(
            tokens,
            "Transport",
            "Unix Socket / Named Pipe or loopback TCP with mandatory per-session Bearer auth.",
            layout::pick(
                tokens,
                vec!["Socket", "Loopback TCP"],
                Some(match settings.mcp.transport {
                    McpTransport::Socket => "Socket",
                    McpTransport::LoopbackTcp => "Loopback TCP",
                }),
                |label: &'static str| {
                    SettingsMessage::SetMcpTransport(if label == "Loopback TCP" {
                        McpTransport::LoopbackTcp
                    } else {
                        McpTransport::Socket
                    })
                },
                150.0,
            ),
        ))
        .push(layout::row(
            tokens,
            "Loopback port",
            "TCP port 1–65535; default 9420. Socket transport ignores the port.",
            layout::text_field(state, tokens, SettingsField::McpLoopbackPort, "9420", 140.0),
        ))
        .into();

    let token_body = Column::new()
        .spacing(8.0 * s)
        .push(
            text("Per-session Bearer token (memory only)")
                .size(style::FONT_HUD * s)
                .font(fonts::GEIST)
                .color(tokens.ui.text_secondary.to_iced()),
        )
        .push(
            container(
                text(state.mcp_token.clone())
                    .size(style::FONT_CONTROL * s)
                    .font(fonts::GEIST_MONO)
                    .color(tokens.ui.text_primary.to_iced()),
            )
            .width(Length::Fill)
            .padding(8.0 * s)
            .style(|_| style::card_surface(tokens)),
        )
        .push(
            row![
                action_button(tokens, "Copy Token", SettingsMessage::CopyMcpToken, true,),
                action_button(
                    tokens,
                    "Copy JSON Snippet",
                    SettingsMessage::CopyMcpSnippet,
                    false,
                ),
            ]
            .spacing(6.0 * s),
        )
        .push(
            text("The token is generated per session and is never serialized into settings.json.")
                .size(style::FONT_HUD * s)
                .font(fonts::GEIST)
                .color(tokens.ui.text_secondary.to_iced()),
        )
        .into();

    let snippet = state.mcp_snippet();
    let snippet_card = layout::card(
        tokens,
        "Client Snippet (read-only)",
        "Paste into Claude Code / Cursor MCP configuration; bridge execution arrives in Phase 5.1.",
        Column::new()
            .spacing(8.0 * s)
            .push(
                container(
                    text(snippet)
                        .size(style::FONT_HUD * s)
                        .font(fonts::GEIST_MONO)
                        .color(tokens.ui.text_primary.to_iced()),
                )
                .width(Length::Fill)
                .padding(8.0 * s)
                .style(|_| style::card_surface(tokens)),
            )
            .push(
                text("Recent MCP commands: none (in-memory journal is wired with the bridge in Phase 5.1).")
                    .size(style::FONT_HUD * s)
                    .font(fonts::GEIST)
                    .color(tokens.ui.text_secondary.to_iced()),
            )
            .into(),
    );

    Column::new()
        .spacing(12.0 * s)
        .width(Length::Fill)
        .push(layout::card(
            tokens,
            "MCP Transport",
            "Changes are stored immediately and take effect when the bridge restarts.",
            connection,
        ))
        .push(layout::card(
            tokens,
            "Session Security",
            "Per-session Bearer auth; no token persistence.",
            token_body,
        ))
        .push(snippet_card)
        .into()
}

pub(super) fn diagnostics_view<'a>(
    state: &'a SettingsModalState,
    tokens: &'a ThemeTokens,
) -> Element<'a, SettingsMessage> {
    let s = tokens.ui_scale;
    let banner = state.diagnostics_banner.clone().unwrap_or_else(|| {
        "Refresh diagnostics to collect GPU/FFmpeg/audio startup information.".to_owned()
    });
    let summary = layout::card(
        tokens,
        "Startup Summary",
        "Collected from the live GPU context, linked FFmpeg runtime and audio transport.",
        container(
            text(banner)
                .size(style::FONT_HUD * s)
                .font(fonts::GEIST_MONO)
                .color(tokens.ui.text_primary.to_iced()),
        )
        .width(Length::Fill)
        .padding(8.0 * s)
        .style(|_| style::card_surface(tokens))
        .into(),
    );

    let actions = Column::new()
        .spacing(8.0 * s)
        .push(
            row![
                action_button(
                    tokens,
                    "Refresh Summary",
                    SettingsMessage::DiagnosticsRefresh,
                    false
                ),
                action_button(
                    tokens,
                    "Open Logs Folder",
                    SettingsMessage::RevealLogs,
                    false
                ),
                action_button(
                    tokens,
                    "Export Diagnostic Bundle (.zip)",
                    SettingsMessage::ExportDiagnosticBundle,
                    true,
                ),
            ]
            .spacing(6.0 * s),
        )
        .push(
            row![
                button(
                    text("Run Bench (v1.1)")
                        .size(style::FONT_CONTROL * s)
                        .font(fonts::GEIST),
                )
                .height(Length::Fixed(style::CONTROL_HEIGHT * s))
                .padding([0.0, 8.0 * s])
                .style(move |_, status| style::button_secondary(tokens, status)),
                text("Built-in kerframe bench launcher is scheduled for v1.1 (ROADMAP 4.22).")
                    .size(style::FONT_HUD * s)
                    .font(fonts::GEIST)
                    .color(tokens.ui.text_secondary.to_iced()),
            ]
            .spacing(8.0 * s)
            .align_y(Alignment::Center),
        );
    let actions = if let Some(status) = &state.status {
        actions.push(
            text(status.as_str())
                .size(style::FONT_HUD * s)
                .font(fonts::GEIST)
                .color(tokens.ui.text_secondary.to_iced()),
        )
    } else {
        actions
    };

    Column::new()
        .spacing(12.0 * s)
        .width(Length::Fill)
        .push(summary)
        .push(layout::card(
            tokens,
            "Diagnostics & Bench",
            "Logs and zip bundles use the composition root diagnostic exporter.",
            actions.into(),
        ))
        .into()
}
