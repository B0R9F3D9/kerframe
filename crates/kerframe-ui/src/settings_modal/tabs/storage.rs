//! Cache & Storage and Proxies tabs.

use iced::Element;
use iced::widget::{Column, button, row, text};
use iced::{Alignment, Length};

use crate::fonts;
use crate::settings_modal::layout;
use crate::settings_modal::{LimitField, SettingsField, SettingsMessage, SettingsModalState};
use crate::style;
use crate::theme::ThemeTokens;
use kerframe_core::{AutoProxyPolicy, CacheScope, L3Category, ProxyCodec, ProxyScale};

fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    let value = bytes as f64;
    if value >= KIB * KIB * KIB {
        format!("{:.2} GiB", value / (KIB * KIB * KIB))
    } else if value >= KIB * KIB {
        format!("{:.1} MiB", value / (KIB * KIB))
    } else if value >= KIB {
        format!("{:.1} KiB", value / KIB)
    } else {
        format!("{bytes} B")
    }
}

fn small_button<'a>(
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

fn path_control<'a>(
    state: &'a SettingsModalState,
    tokens: &'a ThemeTokens,
    field: SettingsField,
    placeholder: &'a str,
    browse: SettingsMessage,
) -> Element<'a, SettingsMessage> {
    let s = tokens.ui_scale;
    row![
        layout::text_field(state, tokens, field, placeholder, 280.0),
        small_button(tokens, "Browse…", browse, false),
    ]
    .spacing(6.0 * s)
    .align_y(Alignment::Start)
    .into()
}

pub(super) fn cache_view<'a>(
    state: &'a SettingsModalState,
    tokens: &'a ThemeTokens,
) -> Element<'a, SettingsMessage> {
    let s = tokens.ui_scale;
    let mut usage = Column::new().spacing(4.0 * s).width(Length::Fill);
    if let Some(snapshot) = state.cache_usage {
        usage = usage
            .push(usage_line(
                tokens,
                "Audio Conform",
                format_bytes(snapshot.audio_conform_bytes),
            ))
            .push(usage_line(
                tokens,
                "Proxies",
                format_bytes(snapshot.proxies_bytes),
            ))
            .push(usage_line(
                tokens,
                "Thumbnails",
                format_bytes(snapshot.thumbnails_bytes),
            ))
            .push(usage_line(
                tokens,
                "Render Cache",
                format_bytes(snapshot.render_cache_bytes),
            ))
            .push(usage_line(
                tokens,
                "Free space",
                snapshot
                    .free_bytes
                    .map_or_else(|| "unavailable".to_owned(), format_bytes),
            ));
    } else {
        usage = usage.push(
            text(if state.cache_loading {
                "Scanning cache usage…"
            } else {
                "Cache usage has not been scanned yet."
            })
            .size(style::FONT_HUD * s)
            .font(fonts::GEIST)
            .color(tokens.ui.text_secondary.to_iced()),
        );
    }
    let usage_card = layout::card(
        tokens,
        "Cache Usage",
        "L3 usage by category and free filesystem space for the active cache root.",
        usage.into(),
    );

    let mut limits = Column::new().spacing(8.0 * s);
    for field in [
        LimitField::L1Vram,
        LimitField::L2Ram,
        LimitField::L3Total,
        LimitField::AudioConform,
        LimitField::Proxies,
        LimitField::Thumbnails,
    ] {
        limits = limits.push(layout::row(
            tokens,
            field.label(),
            field.description(),
            layout::limit_control(state, tokens, field),
        ));
    }
    let limits_card = layout::card(
        tokens,
        "Memory & Disk Limits",
        "Auto uses adaptive budgets; explicit MiB limits are validated before persistence.",
        limits.into(),
    );

    let dir_card = layout::card(
        tokens,
        "Cache Directory",
        "Empty uses the platform cache directory; explicit paths are stored in settings.json.hardware.",
        Column::new()
            .spacing(8.0 * s)
            .push(layout::row(
                tokens,
                "L3 cache directory",
                "Changing the root affects cache scans, purges and new background cache writes.",
                path_control(
                    state,
                    tokens,
                    SettingsField::L3CacheDir,
                    "System cache directory",
                    SettingsMessage::BrowseL3CacheDir,
                ),
            ))
            .into(),
    );

    let maintenance = Column::new()
        .spacing(8.0 * s)
        .push(
            row![
                small_button(
                    tokens,
                    "Purge L1",
                    SettingsMessage::PurgeCache(CacheScope::L1),
                    true,
                ),
                small_button(
                    tokens,
                    "Purge L2",
                    SettingsMessage::PurgeCache(CacheScope::L2),
                    false,
                ),
                small_button(
                    tokens,
                    "Clear Thumbnails",
                    SettingsMessage::PurgeCache(CacheScope::L3(L3Category::Thumbnails)),
                    false,
                ),
                small_button(
                    tokens,
                    "Clear Conform",
                    SettingsMessage::PurgeCache(CacheScope::L3(L3Category::AudioConform)),
                    false,
                ),
                small_button(
                    tokens,
                    "Clear All L3",
                    SettingsMessage::PurgeCache(CacheScope::AllL3),
                    false,
                ),
            ]
            .spacing(6.0 * s),
        )
        .push(
            text(
                state
                    .cache_status
                    .clone()
                    .unwrap_or_else(|| "No maintenance operation run in this session.".to_owned()),
            )
            .size(style::FONT_HUD * s)
            .font(fonts::GEIST)
            .color(tokens.ui.text_secondary.to_iced()),
        );
    let maintenance = if let Some(error) = &state.cache_error {
        maintenance.push(
            text(error.as_str())
                .size(style::FONT_HUD * s)
                .font(fonts::GEIST)
                .color(tokens.ui.danger.to_iced()),
        )
    } else {
        maintenance
    };
    let maintenance_card = layout::card(
        tokens,
        "Cache Maintenance",
        "Purges run safely without touching the active project; active readers may defer eviction.",
        maintenance.into(),
    );

    Column::new()
        .spacing(12.0 * s)
        .width(Length::Fill)
        .push(usage_card)
        .push(limits_card)
        .push(dir_card)
        .push(maintenance_card)
        .into()
}

fn usage_line<'a>(
    tokens: &'a ThemeTokens,
    label: &'a str,
    value: String,
) -> Element<'a, SettingsMessage> {
    let s = tokens.ui_scale;
    row![
        text(label)
            .size(style::FONT_CONTROL * s)
            .font(fonts::GEIST)
            .color(tokens.ui.text_secondary.to_iced())
            .width(Length::Fill),
        text(value)
            .size(style::FONT_CONTROL * s)
            .font(fonts::GEIST_MONO)
            .color(tokens.ui.text_primary.to_iced()),
    ]
    .align_y(Alignment::Center)
    .width(Length::Fill)
    .into()
}

pub(super) fn proxies_view<'a>(
    state: &'a SettingsModalState,
    tokens: &'a ThemeTokens,
) -> Element<'a, SettingsMessage> {
    let s = tokens.ui_scale;
    let settings = &state.draft;

    let policy = Column::new()
        .spacing(8.0 * s)
        .push(layout::row(
            tokens,
            "Auto proxy policy",
            "Off, Above 4K, Heavy Long-GOP, or Always for newly added assets.",
            layout::pick(
                tokens,
                vec!["Off", "Above 4K", "Heavy Long-GOP", "Always"],
                Some(match settings.hardware.auto_proxy_policy {
                    AutoProxyPolicy::Off => "Off",
                    AutoProxyPolicy::Above4K => "Above 4K",
                    AutoProxyPolicy::HeavyLongGop => "Heavy Long-GOP",
                    AutoProxyPolicy::Always => "Always",
                }),
                |label: &'static str| {
                    SettingsMessage::SetAutoProxyPolicy(match label {
                        "Above 4K" => AutoProxyPolicy::Above4K,
                        "Heavy Long-GOP" => AutoProxyPolicy::HeavyLongGop,
                        "Always" => AutoProxyPolicy::Always,
                        _ => AutoProxyPolicy::Off,
                    })
                },
                170.0,
            ),
        ))
        .push(layout::row(
            tokens,
            "Proxy codec",
            "All-Intra family used for proxy generation.",
            layout::pick(
                tokens,
                vec!["ProRes Proxy", "DNxHR LB", "H.264 All-Intra"],
                Some(match settings.hardware.proxy_codec {
                    ProxyCodec::ProResProxy => "ProRes Proxy",
                    ProxyCodec::DnxhrLb => "DNxHR LB",
                    ProxyCodec::H264AllIntra => "H.264 All-Intra",
                }),
                |label: &'static str| {
                    SettingsMessage::SetProxyCodec(match label {
                        "DNxHR LB" => ProxyCodec::DnxhrLb,
                        "H.264 All-Intra" => ProxyCodec::H264AllIntra,
                        _ => ProxyCodec::ProResProxy,
                    })
                },
                170.0,
            ),
        ))
        .push(layout::row(
            tokens,
            "Proxy scale",
            "Half or Quarter resolution; proxy dimensions always stay even and >= 2×2.",
            layout::pick(
                tokens,
                vec!["1/2", "1/4"],
                Some(match settings.hardware.proxy_scale {
                    ProxyScale::Half => "1/2",
                    ProxyScale::Quarter => "1/4",
                }),
                |label: &'static str| {
                    SettingsMessage::SetProxyScale(if label == "1/4" {
                        ProxyScale::Quarter
                    } else {
                        ProxyScale::Half
                    })
                },
                170.0,
            ),
        ))
        .into();

    let location = Column::new()
        .spacing(8.0 * s)
        .push(layout::row(
            tokens,
            "Proxy directory",
            "Empty uses cache_dir/proxies; existing proxies are never regenerated on change.",
            path_control(
                state,
                tokens,
                SettingsField::ProxyDir,
                "cache_dir/proxies",
                SettingsMessage::BrowseProxyDir,
            ),
        ))
        .push(
            text(cache_space_note(state))
                .size(style::FONT_HUD * s)
                .font(fonts::GEIST_MONO)
                .color(tokens.ui.text_secondary.to_iced()),
        )
        .into();

    Column::new()
        .spacing(12.0 * s)
        .width(Length::Fill)
        .push(layout::card(
            tokens,
            "Automatic Proxies",
            "Policy applies to new background proxy tasks; active projects keep existing files.",
            policy,
        ))
        .push(layout::card(
            tokens,
            "Proxy Location",
            "Proxy root and available disk space indicator.",
            location,
        ))
        .into()
}

fn cache_space_note(state: &SettingsModalState) -> String {
    let Some(snapshot) = state.cache_usage else {
        return "Free space: scanning…".to_owned();
    };
    let free = snapshot
        .free_bytes
        .map_or_else(|| "unavailable".to_owned(), format_bytes);
    format!(
        "Proxies on disk: {} · Free space: {}",
        format_bytes(snapshot.proxies_bytes),
        free
    )
}
