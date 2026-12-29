use super::super::LimitField as Limit;
use super::super::SettingsModalState;
use super::super::widgets::{busy, numeric_stepper};
use super::{
    Alignment, F, Fill, M, Page, Theme, action, choices, container, path, reset, row, segments,
    style, text,
};
use kerframe_core::frames::{CacheScope as Scope, L3Category as Category};
use kerframe_core::settings::{
    AutoProxyPolicy as Auto, MemoryLimit, ProxyCodec as Codec, ProxyScale as Scale,
};
use kerframe_design::theme::HexColor;
use kerframe_session::media::CacheUsageSnapshot;
fn bytes(n: u64) -> String {
    for (power, label) in [(30, "GiB"), (20, "MiB"), (10, "KiB")] {
        if n >= 1 << power {
            return format!("{:.2} {label}", n as f64 / (1u64 << power) as f64);
        }
    }
    format!("{n} B")
}
fn segment_tip<'a>(t: &'a Theme, segment: super::View<'a>, label: String) -> super::View<'a> {
    iced::widget::tooltip(
        segment,
        text(label).size(12. * t.ui_scale),
        iced::widget::tooltip::Position::Top,
    )
    .gap(6. * t.ui_scale)
    .delay(std::time::Duration::from_millis(220))
    .style(move |_| style::tooltip_box(t))
    .into()
}
pub(crate) fn cache(p: &mut Page<'_>) {
    let (a, t) = (p.a, p.t);
    let s = t.ui_scale;
    p.group("Storage Overview");
    let refresh = if a.cache_loading {
        busy(t, a, "Calculating…")
    } else {
        action(t, "Refresh", Some(M::RefreshCache), true)
    };
    p.heading_action = Some(
        iced::widget::tooltip(
            refresh,
            text("Recalculate cache usage").size(12. * s),
            iced::widget::tooltip::Position::Top,
        )
        .gap(6. * s)
        .style(move |_| style::tooltip_box(t))
        .into(),
    );
    cache_disk_usage(p);
    cache_budgets(p);
    cache_location(p);
}

fn cache_disk_usage(p: &mut Page<'_>) {
    if !p.matches(
        "Disk usage",
        "Free space",
        "refresh clear purge thumbnails conform proxies render cache",
    ) {
        return;
    }
    cache_usage_panel(p);
    cache_actions(p);
}

fn cache_categories(
    a: &SettingsModalState,
    u: &CacheUsageSnapshot,
    t: &Theme,
) -> [(&'static str, u64, HexColor, MemoryLimit); 4] {
    let q = &a.draft.hardware.l3_quotas;
    [
        (
            "Audio Conform",
            u.audio_conform_bytes,
            t.ui.accent,
            q.audio_conform,
        ),
        ("Proxies", u.proxies_bytes, t.ui.success, q.proxies),
        ("Thumbnails", u.thumbnails_bytes, t.ui.warning, q.thumbnails),
        (
            "Render Cache",
            u.render_cache_bytes,
            t.ui.text_secondary,
            a.draft.hardware.l3_total_limit,
        ),
    ]
}

fn cache_usage_panel(p: &mut Page<'_>) {
    let (a, t) = (p.a, p.t);
    let s = t.ui_scale;
    if let Some(u) = a.cache_usage {
        let categories = cache_categories(a, &u, t);
        let bar = iced::widget::Responsive::new(move |size| {
            let mut bar = row![].height(Fill).width(Fill);
            let total = u.total_bytes();
            let mut remaining = size.width;
            let mut left = categories.iter().filter(|v| v.1 > 0).count();
            for (label, n, color, quota) in categories {
                if n == 0 {
                    continue;
                }
                left -= 1;
                let share = n as f64 / total as f64;
                let width = if left == 0 {
                    remaining
                } else {
                    (size.width * share as f32)
                        .max(4.)
                        .min(remaining - 4. * left as f32)
                };
                remaining -= width;
                let segment = container(iced::widget::space())
                    .height(Fill)
                    .width(width.max(0.))
                    .style(move |_| container::Style {
                        background: Some(color.to_iced().into()),
                        ..Default::default()
                    });
                let limit = match quota {
                    MemoryLimit::Auto => "Auto".into(),
                    MemoryLimit::MiB(n) => format!("{n} MiB"),
                };
                let kind = if label == "Render Cache" {
                    "L3 total"
                } else {
                    "Quota"
                };
                bar = bar.push(segment_tip(
                    t,
                    segment.into(),
                    format!(
                        "{label} · {} ({:.1}%)\n{kind}: {limit}",
                        bytes(n),
                        share * 100.
                    ),
                ));
            }
            if total == 0 {
                return segment_tip(
                    t,
                    container(iced::widget::space())
                        .width(Fill)
                        .height(Fill)
                        .style(|_| style::card_surface(t))
                        .into(),
                    "Cache is empty · 0 B".into(),
                );
            }
            bar.into()
        })
        .height(10. * s);
        let mut legend = row![].spacing(14. * s);
        for (label, n, color, _) in categories {
            legend = legend.push(
                text(format!("● {label}  {}", bytes(n)))
                    .shaping(text::Shaping::Advanced)
                    .size(11.5 * s)
                    .color(color.to_iced()),
            );
        }
        if let Some(n) = u.free_bytes {
            legend = legend.push(text(format!("Free  {}", bytes(n))).size(11.5 * s));
        }
        p.push(
            container(
                iced::widget::column![
                    container(bar).style(|_| style::card_surface(t)),
                    legend.wrap()
                ]
                .spacing(10. * s),
            )
            .padding(12. * s)
            .width(Fill)
            .style(|_| style::card_surface(t))
            .into(),
        );
    }
}

fn cache_actions(p: &mut Page<'_>) {
    let (a, t) = (p.a, p.t);
    let s = t.ui_scale;
    let mut actions = row![].spacing(5. * s);
    for (label, scope) in [
        ("Purge L1", Scope::L1),
        ("Purge L2", Scope::L2),
        ("Clear Thumbnails", Scope::L3(Category::Thumbnails)),
        ("Clear Conform", Scope::L3(Category::AudioConform)),
        ("Clear All L3", Scope::AllL3),
    ] {
        actions = actions.push(action(t, label, Some(M::PurgeCache(scope)), false));
    }
    p.push(
        container(actions.wrap())
            .align_right(Fill)
            .padding([8. * s, 0.])
            .into(),
    );
    if let Some(msg) = a.cache_error.as_ref().or(a.cache_status.as_ref()) {
        p.note(msg);
    }
}

fn cache_budgets(p: &mut Page<'_>) {
    let (a, t) = (p.a, p.t);
    let s = t.ui_scale;
    p.group("Memory & Disk Budgets");
    for field in [
        Limit::L1Vram,
        Limit::L2Ram,
        Limit::L3Total,
        Limit::AudioConform,
        Limit::Proxies,
        Limit::Thumbnails,
    ] {
        let manual = matches!(field.get(&a.draft), MemoryLimit::MiB(_));
        let set = move |manual| M::SetLimitMode { field, manual };
        let mut control = row![segments(t, [("Auto", false), ("Limit", true)], manual, set)]
            .spacing(8. * s)
            .align_y(Alignment::Center);
        if manual {
            control = control.push(numeric_stepper(a, t, field.settings_field(), "MiB"));
        }
        p.row(
            field.label(),
            field.description(),
            "memory disk",
            manual.then(|| set(false)),
            control.into(),
        );
    }
}

fn cache_location(p: &mut Page<'_>) {
    let (a, t) = (p.a, p.t);
    p.group("Cache Location");
    p.field(
        "Cache directory",
        "Store temporary media and render files here.",
        "folder path",
        F::L3CacheDir,
        path(
            a,
            t,
            F::L3CacheDir,
            &kerframe_session::media::resolve_cache_root(None)
                .display()
                .to_string(),
            M::BrowseL3CacheDir,
        ),
    );
}

pub(crate) fn proxies(p: &mut Page<'_>) {
    let (a, t) = (p.a, p.t);
    let h = &a.draft.hardware;
    let d = p.defaults.hardware.clone();
    p.group("Automatic Proxy Generation");
    p.row(
        "Auto-generate proxies",
        "Create lightweight copies for smoother editing.",
        "4k long gop",
        reset(
            h.auto_proxy_policy,
            d.auto_proxy_policy,
            M::SetAutoProxyPolicy,
        ),
        choices(
            t,
            vec![
                ("Off", Auto::Off),
                ("Media above 4K", Auto::Above4K),
                ("Heavy Long-GOP", Auto::HeavyLongGop),
                ("Always", Auto::Always),
            ],
            h.auto_proxy_policy,
            M::SetAutoProxyPolicy,
        ),
    );
    p.row(
        "Proxy codec",
        "Choose the format of generated copies.",
        "prores dnxhr h264",
        reset(h.proxy_codec, d.proxy_codec, M::SetProxyCodec),
        choices(
            t,
            vec![
                ("ProRes Proxy", Codec::ProResProxy),
                ("DNxHR LB", Codec::DnxhrLb),
                ("H.264 All-Intra", Codec::H264AllIntra),
            ],
            h.proxy_codec,
            M::SetProxyCodec,
        ),
    );
    p.row(
        "Proxy resolution",
        "Scale each dimension relative to the original.",
        "",
        reset(h.proxy_scale, d.proxy_scale, M::SetProxyScale),
        segments(
            t,
            [
                ("1/2 (Half)", Scale::Half),
                ("1/4 (Quarter)", Scale::Quarter),
            ],
            h.proxy_scale,
            M::SetProxyScale,
        ),
    );
    p.group("Storage");
    let usage = a.cache_usage.map_or_else(
        || "Checking storage…".into(),
        |u| {
            format!(
                "Used {} · Free {}",
                bytes(u.proxies_bytes),
                u.free_bytes.map_or_else(|| "unknown".into(), bytes)
            )
        },
    );
    p.field(
        "Proxy directory",
        &usage,
        "folder path",
        F::ProxyDir,
        path(a, t, F::ProxyDir, "Cache directory", M::BrowseProxyDir),
    );
}
