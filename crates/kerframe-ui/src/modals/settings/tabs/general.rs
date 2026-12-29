use super::{Alignment, F, M, Page, choices, input, rates, reset, row, segments, text, unit};
use kerframe_core::ColorSpace;
use kerframe_core::settings::{MatchFirstClipPolicy as Match, StartupBehavior as Startup};
pub(crate) fn view(p: &mut Page<'_>) {
    autosave_section(p);
    default_project_section(p);
    behavior_section(p);
}

fn autosave_section(p: &mut Page<'_>) {
    let (a, t) = (p.a, p.t);
    p.group("Autosave");
    p.field(
        "Autosave interval",
        "Checkpoint and backup period in seconds [5–3600] when edits exist; changes between checkpoints are journaled for crash recovery.",
        "backup recovery journal",
        F::AutosaveInterval,
        unit(a, t, F::AutosaveInterval, "sec"),
    );
    p.field(
        "Recovery snapshots",
        "Number of rolling recovery copies kept per project [1–100]; older copies are removed.",
        "backup history",
        F::AutosaveDepth,
        unit(a, t, F::AutosaveDepth, "files"),
    );
}

fn default_project_section(p: &mut Page<'_>) {
    let (a, t) = (p.a, p.t);
    let g = &a.draft.general;
    let d = p.defaults.general.clone();
    let c = &g.default_canvas;
    let dc = &d.default_canvas;
    p.group("Default New Project");
    let sizes = vec![
        ("1920 × 1080 (1080p 16:9)", Some((1920, 1080))),
        ("1080 × 1920 (Shorts 9:16)", Some((1080, 1920))),
        ("2560 × 1440 (1440p)", Some((2560, 1440))),
        ("3840 × 2160 (4K UHD)", Some((3840, 2160))),
        ("1080 × 1080 (1:1)", Some((1080, 1080))),
        ("Custom", None),
    ];
    let size = (c.width, c.height);
    let default = (dc.width, dc.height);
    p.row(
        "Resolution preset",
        "Choose a starting canvas for new projects.",
        "dimensions width height 4k shorts",
        None,
        choices(t, sizes, (!a.custom_size).then_some(size), M::Dimensions),
    );
    p.row(
        "Dimensions",
        "Width and height in pixels.",
        "resolution",
        (size != default
            || a.custom_size
            || a.error(F::DefaultWidth).is_some()
            || a.error(F::DefaultHeight).is_some())
        .then_some(M::Dimensions(Some(default))),
        row![
            input(a, t, F::DefaultWidth, "", 89.),
            text("×").size(13. * t.ui_scale),
            unit(a, t, F::DefaultHeight, "px")
        ]
        .align_y(Alignment::Center)
        .spacing(8. * t.ui_scale)
        .into(),
    );
    let rates_list = vec![
        ("23.976 fps", Some((24000, 1001))),
        ("24 fps", Some((24, 1))),
        ("25 fps", Some((25, 1))),
        ("29.97 fps", Some((30000, 1001))),
        ("30 fps", Some((30, 1))),
        ("50 fps", Some((50, 1))),
        ("59.94 fps", Some((60000, 1001))),
        ("60 fps", Some((60, 1))),
        ("Custom", None),
    ];
    let fps = (c.fps.num, c.fps.den);
    let custom = a.custom_fps || !rates_list.iter().any(|v| v.1 == Some(fps));
    let mut rate = iced::widget::column![choices(t, rates_list, (!custom).then_some(fps), M::Fps)]
        .spacing(6. * t.ui_scale);
    if custom {
        rate = rate.push(
            row![
                input(a, t, F::DefaultFpsNum, "", 108.),
                text("/").size(13. * t.ui_scale),
                input(a, t, F::DefaultFpsDen, "", 108.)
            ]
            .spacing(8. * t.ui_scale)
            .align_y(Alignment::Center),
        );
    }
    p.row(
        "Frame rate",
        "Frames per second on the timeline.",
        "fps",
        (custom || c.fps != dc.fps).then_some(M::Fps(Some((dc.fps.num, dc.fps.den)))),
        rate.into(),
    );
    p.field(
        "Audio sample rate",
        "Set the project mixing frequency.",
        "hz",
        F::DefaultSampleRate,
        rates(a, t, F::DefaultSampleRate),
    );
    p.row(
        "Color space",
        "Set the working color space for video.",
        "sdr rec709",
        None,
        choices(
            t,
            vec![("Rec.709 (SDR)", ColorSpace::Bt709)],
            c.color_space,
            M::SetColorSpace,
        ),
    );
}

fn behavior_section(p: &mut Page<'_>) {
    let (a, t) = (p.a, p.t);
    let g = &a.draft.general;
    let d = p.defaults.general.clone();
    p.group("Behavior");
    p.row(
        "Match first clip",
        "Match the canvas to the first video you import.",
        "import",
        reset(g.match_first_clip, d.match_first_clip, M::SetMatchFirstClip),
        segments(
            t,
            [
                ("Ask", Match::Ask),
                ("Always", Match::Always),
                ("Never", Match::Never),
            ],
            g.match_first_clip,
            M::SetMatchFirstClip,
        ),
    );
    p.field(
        "Interface language",
        "Choose the preferred language for menus.",
        "locale",
        F::UiLanguage,
        choices(
            t,
            vec![("System Default", ""), ("English", "en"), ("Русский", "ru")],
            a.text(F::UiLanguage),
            |v| M::TextChanged(F::UiLanguage, v.into()),
        ),
    );
    p.row(
        "On startup",
        "Choose what opens when you launch Kerframe.",
        "welcome recent",
        reset(g.startup, d.startup, M::SetStartup),
        segments(
            t,
            [
                ("Welcome Screen", Startup::Welcome),
                ("Reopen Last Project", Startup::LastProject),
            ],
            g.startup,
            M::SetStartup,
        ),
    );
}
