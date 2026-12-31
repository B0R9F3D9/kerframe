use super::super::widgets::numeric_stepper;
use super::{
    F, Fill, M, Page, Theme, View, action, container, pick, reset, row, segments, style, text,
    toggle,
};
use kerframe_core::settings::ToastPosition::*;
use kerframe_core::settings::WaveformStyle;
use kerframe_design::icons::Icon;
fn title(id: &str) -> String {
    id.split('-')
        .map(|word| {
            if word == "oled" {
                "OLED".into()
            } else {
                let mut chars = word.chars();
                chars.next().map_or_else(String::new, |c| {
                    format!("{}{}", c.to_uppercase(), chars.as_str())
                })
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}
pub(crate) fn view(p: &mut Page<'_>) {
    theme_section(p);
    typography_section(p);
    timeline_section(p);
}

fn theme_section(p: &mut Page<'_>) {
    let (a, t) = (p.a, p.t);
    let x = &a.draft.appearance;
    let d = p.defaults.appearance.clone();
    p.modified |= a.draft.theme_overrides != p.defaults.theme_overrides;
    p.group("Theme");
    p.row(
        "Theme",
        "Choose the colors of the editor.",
        "dark light",
        (a.draft.theme != p.defaults.theme).then(|| M::SetTheme(p.defaults.theme.clone())),
        pick(
            t,
            a.theme_ids.iter().map(|id| title(id)).collect(),
            title(&a.draft.theme),
            move |name| {
                M::SetTheme(
                    a.theme_ids
                        .iter()
                        .find(|id| title(id) == name)
                        .unwrap_or(&a.draft.theme)
                        .clone(),
                )
            },
            240.,
        ),
    );
    p.row(
        "Lock neutral player background",
        "Keep the video viewport neutral dark regardless of theme.",
        "preview",
        reset(
            a.draft.lock_viewport_neutral,
            p.defaults.lock_viewport_neutral,
            M::SetLockViewportNeutral,
        ),
        toggle(t, a.draft.lock_viewport_neutral, M::SetLockViewportNeutral),
    );
    let positions = [
        TopLeft,
        TopCenter,
        TopRight,
        BottomLeft,
        BottomCenter,
        BottomRight,
    ];
    let label = |p| match p {
        TopLeft => "Top Left",
        TopCenter => "Top Center",
        TopRight => "Top Right",
        BottomLeft => "Bottom Left",
        BottomCenter => "Bottom Center",
        BottomRight => "Bottom Right",
    };
    p.row(
        "Notification position",
        "Place notifications in the editor.",
        "toast alerts",
        reset(x.toast_position, d.toast_position, M::SetToastPosition),
        pick(
            t,
            positions.map(label).to_vec(),
            label(x.toast_position),
            move |name| {
                M::SetToastPosition(
                    positions
                        .into_iter()
                        .find(|&p| label(p) == name)
                        .unwrap_or_default(),
                )
            },
            240.,
        ),
    );
}

fn typography_section(p: &mut Page<'_>) {
    let (a, t) = (p.a, p.t);
    p.group("Typography & Density");
    p.field(
        "UI scale",
        "Resize the editor and its controls.",
        "zoom",
        F::UiScale,
        numeric_stepper(a, t, F::UiScale, "%"),
    );
    for (f, label, base, desc) in [
        (
            F::UiFont,
            "UI font",
            "Geist (Built-in)",
            "Labels and menus.",
        ),
        (
            F::MonoFont,
            "Monospace font",
            "Geist Mono (Built-in)",
            "Timecodes and numeric fields.",
        ),
    ] {
        let mut names = vec![base.to_owned()];
        names.extend(
            a.font_names
                .iter()
                .filter(|v| f == F::UiFont || v.1)
                .map(|v| v.0.clone()),
        );
        let current = if a.text(f).is_empty() {
            base
        } else {
            a.text(f)
        };
        p.field(
            label,
            desc,
            "typeface",
            f,
            pick(
                t,
                names,
                current.to_owned(),
                move |v| M::TextChanged(f, if v == base { String::new() } else { v }),
                240.,
            ),
        );
    }
    p.field(
        "Base font size",
        "Set the text size before scaling (9–24 px).",
        "",
        F::BaseFontSize,
        numeric_stepper(a, t, F::BaseFontSize, "px"),
    );
}

fn timeline_section(p: &mut Page<'_>) {
    let (a, t) = (p.a, p.t);
    let x = &a.draft.appearance;
    let d = p.defaults.appearance.clone();
    p.group("Timeline Display");
    p.row(
        "Filmstrip thumbnails",
        "Show frames along video clips.",
        "preview",
        reset(
            x.show_timeline_thumbnails,
            d.show_timeline_thumbnails,
            M::SetShowTimelineThumbnails,
        ),
        toggle(t, x.show_timeline_thumbnails, M::SetShowTimelineThumbnails),
    );
    p.row(
        "Clip badges",
        "Show clip status indicators.",
        "",
        reset(x.show_clip_badges, d.show_clip_badges, M::SetShowClipBadges),
        toggle(t, x.show_clip_badges, M::SetShowClipBadges),
    );
    p.row(
        "Waveform style",
        "Display both polarities or only the amplitude.",
        "audio",
        reset(x.waveform_style, d.waveform_style, M::SetWaveformStyle),
        segments(
            t,
            [
                ("Bipolar", WaveformStyle::Bipolar),
                ("Rectified", WaveformStyle::Rectified),
            ],
            x.waveform_style,
            M::SetWaveformStyle,
        ),
    );
    p.group("Pinned Effects");
    if p.matches("Favorites", "", "star") {
        if x.effect_favorites.is_empty() {
            p.note("No pinned effects yet. Star effects in the Effects panel to pin them here.");
        } else {
            p.modified = true;
            let mut chips = row![].spacing(5. * t.ui_scale);
            for id in &x.effect_favorites {
                chips = chips.push(button_chip(t, id));
            }
            p.push(
                chips
                    .push(action(t, "Clear All", Some(M::ClearFavorites), true))
                    .wrap()
                    .into(),
            );
        }
    }
}

fn button_chip<'a>(t: &'a Theme, id: &'a str) -> View<'a> {
    iced::widget::button(
        container(
            iced::widget::row![
                text(id).size(12. * t.ui_scale),
                Icon::X.view(13. * t.ui_scale)
            ]
            .spacing(6. * t.ui_scale)
            .align_y(iced::Center),
        )
        .center_y(Fill),
    )
    .height(28. * t.ui_scale)
    .padding([0., 8. * t.ui_scale])
    .style(|_, status| style::button_secondary(t, status))
    .on_press(M::RemoveEffectFavorite(id.to_owned()))
    .into()
}
