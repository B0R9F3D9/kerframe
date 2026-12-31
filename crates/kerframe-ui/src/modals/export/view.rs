use iced::{
    Alignment, Fill, Size,
    widget::{
        button, column, container, mouse_area, opaque, responsive, row, scrollable, space, stack,
        text, text_input,
    },
};
use kerframe_core::Project;
use kerframe_core::export::EncoderInfo;
use kerframe_design::icons::Icon;

use super::{BUILTIN_PRESETS, ExportModalMessage as M, ExportModalState as State, fields, monitor};
use kerframe_design::{
    fonts,
    style::{self, divider},
    theme::ThemeTokens as Theme,
};

use super::controls::{View, action, fps_label, heading};

pub(crate) fn view<'a>(
    state: &'a State,
    t: &'a Theme,
    project: &'a Project,
    encoders: &'a [EncoderInfo],
) -> View<'a> {
    responsive(move |size| {
        let backdrop = opaque(mouse_area(space().width(Fill).height(Fill)).on_press(M::Close));
        let layer = container(opaque(card(state, t, project, encoders, size)))
            .center(Fill)
            .style(move |_| style::modal_backdrop(t));
        stack![backdrop, layer].width(Fill).height(Fill).into()
    })
    .into()
}

pub(crate) fn card<'a>(
    state: &'a State,
    t: &'a Theme,
    project: &'a Project,
    encoders: &'a [EncoderInfo],
    size: Size,
) -> View<'a> {
    let s = t.ui_scale;
    let width = (960. * s)
        .min((size.width - 48. * s).max(640. * s))
        .min(size.width);
    let height = (size.height - 64. * s).min(760. * s).max(0.);
    let compact = width < 832. * s;
    let form = fields::Form {
        state,
        t,
        project,
        encoders,
        compact,
    };
    // PickList owns its open state; wrapping the body on Escape recreates the
    // controls so the closed dropdown matches `menu_epoch` parity.
    let form_body: View<'a> = if state.menu_epoch.is_multiple_of(2) {
        form.body()
    } else {
        row![form.body()].width(Fill).into()
    };
    let body = container(form_body).width(Fill).padding([6. * s, 20. * s]);

    let panel = container(
        column![
            header(state, t),
            divider(t, false),
            form.output(),
            divider(t, false),
            scroll(t, body.into()),
            divider(t, false),
            monitor::section(state, t, encoders, compact)
        ]
        .height(Fill),
    )
    .width(Fill)
    .style(move |_| container::Style {
        background: Some(t.ui.bg_base.to_iced().into()),
        ..Default::default()
    });

    let shortcut = container(
        text("Esc  Close")
            .size(style::FONT_HUD * s)
            .color(t.ui.text_muted.to_iced()),
    )
    .padding([0., 14. * s])
    .width(SIDEBAR_WIDTH * s);
    let summary = container(footer(state, t, project, compact))
        .width(Fill)
        .style(move |_| container::Style {
            background: Some(t.ui.bg_base.to_iced().into()),
            ..Default::default()
        });

    container(column![
        row![sidebar(state, t), divider(t, true), panel].height(Fill),
        divider(t, false),
        row![shortcut, divider(t, true), summary]
            .height(iced::Length::Shrink)
            .align_y(Alignment::Center)
    ])
    .padding(t.metrics.border_width)
    .width(width)
    .height(height)
    .clip(true)
    .style(move |_| style::modal_card(t))
    .into()
}

fn scroll<'a>(t: &'a Theme, body: View<'a>) -> View<'a> {
    let s = t.ui_scale;
    scrollable(body)
        .height(Fill)
        .width(Fill)
        .direction(scrollable::Direction::Vertical(
            scrollable::Scrollbar::new()
                .width(6. * s)
                .scroller_width(6. * s)
                .margin(2. * s),
        ))
        .style(move |theme, status| style::thin_scrollbar(t, theme, status))
        .into()
}

fn header<'a>(state: &'a State, t: &'a Theme) -> View<'a> {
    let s = t.ui_scale;
    let title = state
        .selected_template
        .as_deref()
        .or_else(|| {
            BUILTIN_PRESETS
                .iter()
                .find(|(preset, _)| Some(*preset) == state.active_preset)
                .map(|(_, label)| *label)
        })
        .unwrap_or("Custom Export");

    row![
        heading(t, title)
            .size(15. * s)
            .width(Fill)
            .wrapping(text::Wrapping::None),
        action(t, "Copy JSON", Some(M::CopyConfigJson), style::button_ghost),
        button(container(Icon::X.view(16. * s)).center(Fill))
            .width(28. * s)
            .height(28. * s)
            .padding(0)
            .on_press(M::Close)
            .style(move |_, status| style::button_ghost(t, status))
    ]
    .align_y(Alignment::Center)
    .spacing(8. * s)
    .padding([10. * s, 20. * s])
    .into()
}

fn nav_item<'a>(t: &'a Theme, label: &'a str, active: bool, message: M) -> View<'a> {
    let s = t.ui_scale;
    let stripe = container(space())
        .height(16. * s)
        .width(2. * s)
        .style(move |_| container::Style {
            background: active.then(|| t.ui.accent.to_iced().into()),
            ..Default::default()
        });

    button(
        row![
            stripe,
            text(label)
                .size(13. * s)
                .width(Fill)
                .wrapping(text::Wrapping::None)
        ]
        .spacing(9. * s)
        .align_y(Alignment::Center)
        .height(Fill),
    )
    .padding(0)
    .height(32. * s)
    .width(Fill)
    .clip(true)
    .on_press(message)
    .style(move |_, status| {
        let mut item = style::button_ghost(t, status);
        if active {
            item.background = Some(t.ui.bg_hover.to_iced().into());
            item.text_color = t.ui.text_primary.to_iced();
        }
        item
    })
    .into()
}

const SIDEBAR_WIDTH: f32 = 224.;

fn sidebar<'a>(state: &'a State, t: &'a Theme) -> View<'a> {
    let s = t.ui_scale;
    let muted = |label: &'a str| {
        text(label)
            .size(style::FONT_HUD * s)
            .color(t.ui.text_muted.to_iced())
    };
    let group = |label| {
        container(muted(label)).padding(iced::Padding::from([5. * s, 10. * s]).top(12. * s))
    };
    let selected = state.selected_template.as_deref();
    let mut list = column![group("PRESETS")].spacing(2. * s);
    for (preset, name) in BUILTIN_PRESETS {
        let active = selected.is_none() && state.active_preset == Some(preset);
        list = list.push(nav_item(t, name, active, M::SelectPreset(preset)));
    }
    list = list
        .push(nav_item(
            t,
            "Custom",
            selected.is_none() && state.active_preset.is_none(),
            M::SelectCustom,
        ))
        .push(group("TEMPLATES"));

    if state.templates.is_empty() {
        list = list.push(container(muted("No saved templates")).padding([6. * s, 10. * s]));
    }
    for template in &state.templates {
        list = list.push(nav_item(
            t,
            &template.name,
            selected == Some(template.name.as_str()),
            M::SelectTemplate(template.name.clone()),
        ));
    }

    let input = text_input("Template name…", &state.custom_preset_name)
        .size(12. * s)
        .padding([7. * s, 8. * s])
        .on_input(M::CustomPresetName)
        .style(move |_, status| {
            style::input_text(t, matches!(status, text_input::Status::Focused { .. }))
        });
    let mut tools = column![
        input,
        row![
            action(
                t,
                "Save",
                (!state.custom_preset_name.trim().is_empty()).then_some(M::SaveTemplate),
                style::button_secondary
            )
            .width(Fill),
            action(
                t,
                "Delete",
                selected.map(|_| M::DeleteTemplate),
                style::button_secondary
            )
            .width(Fill)
        ]
        .spacing(6. * s)
    ]
    .spacing(8. * s)
    .padding([10. * s, 4. * s]);
    if let Some(notice) = &state.template_notice {
        tools = tools.push(
            text(notice)
                .size(11. * s)
                .color(t.ui.text_secondary.to_iced()),
        );
    }

    column![
        container(heading(t, "Export"))
            .padding([12. * s, 14. * s])
            .center_y(48. * s),
        divider(t, false),
        scroll(
            t,
            container(list.push(tools))
                .padding([0., 10. * s])
                .width(Fill)
                .into()
        )
    ]
    .width(SIDEBAR_WIDTH * s)
    .height(Fill)
    .into()
}

pub(crate) fn summary(state: &State, project: &Project) -> Vec<String> {
    let c = &state.config;
    let mut parts = Vec::new();
    if c.include_video {
        let (w, h) = c.resolved_dimensions(project.canvas.width, project.canvas.height);
        let fps = fps_label(c.resolved_fps(project.canvas.fps));
        let codec = match c.codec.as_str() {
            "h264" => "H.264",
            "hevc" => "HEVC",
            "av1" => "AV1",
            "prores" => "ProRes",
            "dnxhr" => "DNxHR",
            "vp9" => "VP9",
            other => other,
        };
        parts.extend([format!("{w}×{h}"), format!("{fps} fps"), codec.to_owned()]);
    } else if c.include_audio {
        parts.push("Audio only".into());
    }
    if c.include_audio {
        let codec = match c.resolved_audio_codec() {
            kerframe_core::export::AudioCodec::Aac => "AAC",
            kerframe_core::export::AudioCodec::Opus => "Opus",
        };
        parts.push(format!("{codec} {}k", c.resolved_audio_bitrate_kbps()));
    }
    parts
}

fn footer<'a>(state: &'a State, t: &'a Theme, project: &Project, compact: bool) -> View<'a> {
    let s = t.ui_scale;
    let running = state.is_running();
    let mut actions = row![].spacing(6. * s);
    if running {
        actions = actions.push(action(
            t,
            "Cancel",
            Some(M::CancelExport),
            style::button_danger,
        ));
    }
    actions = actions
        .push(action(t, "Close", Some(M::Close), style::button_secondary))
        .push(action(
            t,
            "Export",
            (!running && state.validation_error.is_none()).then_some(M::StartExport),
            style::button_primary,
        ));

    let mut info = row![]
        .spacing(6. * s)
        .align_y(Alignment::Center)
        .width(Fill);
    for label in summary(state, project) {
        let badge = container(
            text(label)
                .font(fonts::GEIST_MONO)
                .size(11. * s)
                .color(t.ui.text_primary.to_iced()),
        )
        .padding([2. * s, 6. * s])
        .style(move |_| container::Style {
            background: Some(t.ui.bg_surface.to_iced().into()),
            border: iced::Border::default().rounded(t.metrics.radius_sm),
            ..Default::default()
        });
        info = info.push(badge);
    }

    let info = info
        .push(
            text(state.estimated_file_size_label(project))
                .font(fonts::GEIST_MONO)
                .size(11. * s)
                .color(t.ui.accent.to_iced()),
        )
        .wrap();

    let mut bar = column![].spacing(6. * s).padding([10. * s, 20. * s]);
    if let Some(error) = &state.validation_error {
        bar = bar.push(text(error).size(12. * s).color(t.ui.danger.to_iced()));
    }

    if compact {
        bar.push(info)
            .push(container(actions).align_right(Fill))
            .into()
    } else {
        bar.push(
            row![info, actions]
                .spacing(10. * s)
                .align_y(Alignment::Center),
        )
        .into()
    }
}
